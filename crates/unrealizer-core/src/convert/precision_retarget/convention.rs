// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Skeleton rotation conventions, lossless convention conversion, cycle-safe
//! forward kinematics, and shared SO(3)/quaternion helpers.
//!
//! ## Unrealizer IR Quaternion Convention
//! - [`SkeletonConvention::LegacyUnreal`] (UE1–UE3, PSK/PSA, UE45 readers):
//!   root bone (`b == 0`) stores its unconjugated local quaternion `q_local`;
//!   every non-root bone (`b > 0`) stores `qconj(q_local)`.
//! - [`SkeletonConvention::Standard`] (raw UE5/glTF/FBX): every bone stores
//!   its unconjugated local quaternion `q_local`.

use crate::convert::vertex_to_skeletal::procrustes::{
    detect_legacy_unreal_convention, eval_fk_with_convention, mat3_mul, mat3_mul_vec, quat_conj,
    quat_dot, quat_mul, quat_normalize, quat_to_mat3, Mat3, Transform3, MAT3_IDENTITY,
    QUAT_IDENTITY,
};
use crate::ir::{IrAnimSequence, IrSkeletalMesh, IrSkeleton};

/// Storage convention for local bone quaternions in [`IrSkeleton`] and
/// [`IrAnimSequence`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkeletonConvention {
    /// Root (`b == 0`) unconjugated; all `b > 0` conjugated.
    LegacyUnreal,
    /// All bones (`b >= 0`) unconjugated.
    Standard,
}

/// Convert a stored IR local quaternion for bone `bone_idx` into a standard
/// right-acting local quaternion (`R(q_parent) * R(q_local)`).
#[inline]
pub fn stored_to_local_quat(
    q_stored: [f32; 4],
    bone_idx: usize,
    conv: SkeletonConvention,
) -> [f32; 4] {
    let q = quat_normalize(q_stored);
    if conv == SkeletonConvention::LegacyUnreal && bone_idx > 0 {
        quat_conj(q)
    } else {
        q
    }
}

/// Convert a standard right-acting local quaternion for bone `bone_idx` into
/// the stored IR quaternion under `conv` (conjugating strictly when `b > 0`
/// for [`SkeletonConvention::LegacyUnreal`]).
#[inline]
pub fn local_to_stored_quat(
    q_local: [f32; 4],
    bone_idx: usize,
    conv: SkeletonConvention,
) -> [f32; 4] {
    let q = quat_normalize(q_local);
    if conv == SkeletonConvention::LegacyUnreal && bone_idx > 0 {
        quat_conj(q)
    } else {
        q
    }
}

/// Return true when every bone's parent is either `< 0` or strictly `< i`.
#[inline]
pub(crate) fn is_standard_topo(skel: &IrSkeleton) -> bool {
    skel.bones
        .iter()
        .enumerate()
        .all(|(i, b)| b.parent < 0 || (b.parent as usize) < i)
}

/// Compute a cycle-safe, OOB-safe topological traversal order `(order, parents)`.
/// Any out-of-bounds, self-referential, or cyclic parent link is sanitized to
/// `None` so FK and ancestor walks never panic or infinite-loop.
pub(crate) fn safe_topo_order(skel: &IrSkeleton) -> (Vec<usize>, Vec<Option<usize>>) {
    let n = skel.bones.len();
    if is_standard_topo(skel) {
        let order: Vec<usize> = (0..n).collect();
        let parents = skel
            .bones
            .iter()
            .map(|b| (b.parent >= 0).then_some(b.parent as usize))
            .collect();
        return (order, parents);
    }

    let mut parents = vec![None; n];
    let mut order = Vec::with_capacity(n);
    // 0 = unvisited, 1 = on active stack, 2 = completed
    let mut state = vec![0u8; n];

    for start in 0..n {
        if state[start] == 2 {
            continue;
        }
        // Iterative DFS to prevent stack overflow on pathological chains.
        let mut stack: Vec<(usize, bool)> = vec![(start, false)];
        while let Some((node, post)) = stack.pop() {
            if post {
                if state[node] != 2 {
                    state[node] = 2;
                    order.push(node);
                }
                continue;
            }
            if state[node] != 0 {
                continue;
            }
            state[node] = 1;
            stack.push((node, true));

            let p_raw = skel.bones[node].parent;
            if p_raw >= 0 {
                let p = p_raw as usize;
                if p < n && p != node && state[p] != 1 {
                    parents[node] = Some(p);
                    if state[p] == 0 {
                        stack.push((p, false));
                    }
                }
            }
        }
    }

    (order, parents)
}

/// Collect parent-chain ancestor indices starting from `start` (excluding
/// `start` itself), guarding against out-of-bounds parents and cycles.
pub(crate) fn safe_ancestors(skel: &IrSkeleton, start: usize) -> Vec<usize> {
    let n = skel.bones.len();
    if start >= n {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut visited = vec![false; n];
    visited[start] = true;
    let mut cur = start;
    while let Some(bone) = skel.bones.get(cur) {
        let p_raw = bone.parent;
        if p_raw < 0 {
            break;
        }
        let p = p_raw as usize;
        if p >= n || visited[p] {
            break;
        }
        visited[p] = true;
        out.push(p);
        cur = p;
    }
    out
}

/// Detect whether `mesh` / `skel` stores non-root (`b > 0`) local rotations
/// conjugated ([`SkeletonConvention::LegacyUnreal`]) or unconjugated
/// ([`SkeletonConvention::Standard`]).
///
/// Reuses [`procrustes::detect_legacy_unreal_convention`] directly when `skel`
/// matches `mesh.skeleton`, with an additional full-coverage check for small
/// meshes or external skeletons (`USkeleton`).
pub fn detect_convention(mesh: &IrSkeletalMesh, skel: &IrSkeleton) -> SkeletonConvention {
    if skel.bones.len() <= 1 || mesh.vertices.is_empty() {
        return SkeletonConvention::Standard;
    }

    let same_skel = skel.bones.len() == mesh.skeleton.bones.len()
        && skel
            .bones
            .iter()
            .zip(&mesh.skeleton.bones)
            .all(|(a, b)| a == b);

    if same_skel && is_standard_topo(skel) && detect_legacy_unreal_convention(mesh) {
        return SkeletonConvention::LegacyUnreal;
    }

    let score = |conv: SkeletonConvention| -> Option<f32> {
        let g = eval_world_bind_transforms(skel, conv);
        let step = (mesh.vertices.len() / 256).max(1);
        let mut child_total = 0.0f64;
        let mut child_count = 0usize;
        let mut any_total = 0.0f64;
        let mut any_count = 0usize;

        for v in mesh.vertices.iter().step_by(step) {
            let Some(inf) = v
                .influences
                .iter()
                .filter(|i| (i.bone as usize) < g.len() && i.weight > 0.0)
                .max_by(|a, b| a.weight.total_cmp(&b.weight))
            else {
                continue;
            };
            let b = inf.bone as usize;
            let bt = g[b].1;
            let d = vec3_dist(v.position, bt) as f64;
            if !d.is_finite() {
                continue;
            }
            if b > 0 {
                child_total += d;
                child_count += 1;
            }
            any_total += d;
            any_count += 1;
        }

        if child_count > 0 {
            Some((child_total / child_count as f64) as f32)
        } else if any_count > 0 {
            Some((any_total / any_count as f64) as f32)
        } else {
            None
        }
    };

    match (
        score(SkeletonConvention::Standard),
        score(SkeletonConvention::LegacyUnreal),
    ) {
        (Some(std_s), Some(leg_s)) if leg_s + 1e-4 < std_s => SkeletonConvention::LegacyUnreal,
        _ => SkeletonConvention::Standard,
    }
}

/// Losslessly convert `skel` bind rotations and all `anims` rotation tracks
/// from `from` to [`SkeletonConvention::LegacyUnreal`] (conjugating strictly
/// on `b > 0`).
pub fn convert_skeleton_to_legacy_unreal(
    skel: &mut IrSkeleton,
    anims: &mut [IrAnimSequence],
    from: SkeletonConvention,
) {
    if from == SkeletonConvention::LegacyUnreal {
        return;
    }
    for (b, bone) in skel.bones.iter_mut().enumerate() {
        if b > 0 {
            bone.bind_rotation = quat_conj(quat_normalize(bone.bind_rotation));
        } else {
            bone.bind_rotation = quat_normalize(bone.bind_rotation);
        }
    }
    for seq in anims.iter_mut() {
        for tr in &mut seq.tracks {
            if tr.bone > 0 {
                for q in &mut tr.rotations {
                    *q = quat_conj(quat_normalize(*q));
                }
            } else {
                for q in &mut tr.rotations {
                    *q = quat_normalize(*q);
                }
            }
        }
    }
}

/// Losslessly convert `skel` bind rotations and all `anims` rotation tracks
/// from `from` to [`SkeletonConvention::Standard`] (conjugating strictly on
/// `b > 0` when `from == LegacyUnreal`).
pub fn convert_skeleton_to_standard(
    skel: &mut IrSkeleton,
    anims: &mut [IrAnimSequence],
    from: SkeletonConvention,
) {
    if from == SkeletonConvention::Standard {
        return;
    }
    for (b, bone) in skel.bones.iter_mut().enumerate() {
        if b > 0 {
            bone.bind_rotation = quat_conj(quat_normalize(bone.bind_rotation));
        } else {
            bone.bind_rotation = quat_normalize(bone.bind_rotation);
        }
    }
    for seq in anims.iter_mut() {
        for tr in &mut seq.tracks {
            if tr.bone > 0 {
                for q in &mut tr.rotations {
                    *q = quat_conj(quat_normalize(*q));
                }
            } else {
                for q in &mut tr.rotations {
                    *q = quat_normalize(*q);
                }
            }
        }
    }
}

/// Evaluate world-space bind transforms `(R, t)` for every bone in `skel`
/// under `conv`, with cycle/OOB parent guards.
pub fn eval_world_bind_transforms(skel: &IrSkeleton, conv: SkeletonConvention) -> Vec<Transform3> {
    eval_world_transforms_with_locals(skel, None, conv)
}

/// Evaluate world-space transforms `(R, t)` for every bone at `frame` of `anim`
/// under `conv`, with cycle/OOB parent guards.
pub fn eval_world_frame_transforms(
    skel: &IrSkeleton,
    anim: &IrAnimSequence,
    frame: usize,
    conv: SkeletonConvention,
) -> Vec<Transform3> {
    let locals = sample_anim_locals(skel, anim, frame);
    eval_world_transforms_with_locals(skel, Some(&locals), conv)
}

/// Evaluate world-space transforms `(R, t)` for `skel` given optional local
/// `(rotation, translation)` overrides under `conv`.
pub fn eval_world_transforms_with_locals(
    skel: &IrSkeleton,
    locals: Option<&[([f32; 4], [f32; 3])]>,
    conv: SkeletonConvention,
) -> Vec<Transform3> {
    if is_standard_topo(skel) {
        return eval_fk_with_convention(skel, locals, conv == SkeletonConvention::LegacyUnreal);
    }

    let n = skel.bones.len();
    let (order, safe_parents) = safe_topo_order(skel);
    let mut globals = vec![(MAT3_IDENTITY, [0.0f32; 3]); n];
    for &i in &order {
        let bone = &skel.bones[i];
        let (q_raw, t_loc) = locals
            .and_then(|arr| arr.get(i).copied())
            .unwrap_or((bone.bind_rotation, bone.bind_translation));
        let q = stored_to_local_quat(q_raw, i, conv);
        let r_loc = quat_to_mat3(q);
        if let Some(p) = safe_parents[i] {
            let (rp, tp) = globals[p];
            let r_w = mat3_mul(&rp, &r_loc);
            let off = mat3_mul_vec(&rp, t_loc);
            globals[i] = (r_w, [tp[0] + off[0], tp[1] + off[1], tp[2] + off[2]]);
        } else {
            globals[i] = (r_loc, t_loc);
        }
    }
    globals
}

/// Sample local `(rotation, translation)` for every bone in `skel` at `frame`
/// of `anim`, falling back to bind transforms for unkeyed bones.
pub(crate) fn sample_anim_locals(
    skel: &IrSkeleton,
    anim: &IrAnimSequence,
    frame: usize,
) -> Vec<([f32; 4], [f32; 3])> {
    sample_anim_fractional(skel, anim, frame as f32)
}

/// Interpolate local keys before composing the hierarchy.
pub(crate) fn sample_anim_fractional(
    skel: &IrSkeleton,
    anim: &IrAnimSequence,
    frame: f32,
) -> Vec<([f32; 4], [f32; 3])> {
    let n = skel.bones.len();
    let mut out: Vec<([f32; 4], [f32; 3])> = skel
        .bones
        .iter()
        .map(|b| (b.bind_rotation, b.bind_translation))
        .collect();
    let rate = if anim.rate.is_finite() && anim.rate > 1e-3 {
        anim.rate
    } else {
        30.0
    };
    let t = frame / rate;

    for tr in &anim.tracks {
        if tr.bone >= n {
            continue;
        }
        let rot_n = tr.rotations.len();
        let trans_n = tr.translations.len();
        if tr.times.len() >= 2 && tr.times.len() == rot_n.max(trans_n) {
            let tn = tr.times.len();
            let (i0, i1, frac) = if t <= tr.times[0] {
                (0, 0, 0.0)
            } else if t >= tr.times[tn - 1] {
                (tn - 1, tn - 1, 0.0)
            } else {
                let k = tr.times.partition_point(|&x| x <= t).max(1).min(tn - 1);
                let (a, b) = (tr.times[k - 1], tr.times[k]);
                if (t - a).abs() <= 1e-6 || b <= a {
                    (k - 1, k - 1, 0.0)
                } else {
                    (k - 1, k, ((t - a) / (b - a)).clamp(0.0, 1.0))
                }
            };
            if rot_n > 0 {
                let r0 = tr.rotations[i0.min(rot_n - 1)];
                let r1 = tr.rotations[i1.min(rot_n - 1)];
                out[tr.bone].0 = if i0 == i1 {
                    quat_normalize(r0)
                } else {
                    quat_slerp(r0, r1, frac)
                };
            }
            if trans_n > 0 {
                let p0 = tr.translations[i0.min(trans_n - 1)];
                let p1 = tr.translations[i1.min(trans_n - 1)];
                out[tr.bone].1 = if i0 == i1 {
                    p0
                } else {
                    vec3_lerp(p0, p1, frac)
                };
            }
        } else {
            let i = frame.floor() as usize;
            let frac = frame.fract();
            if rot_n > 0 {
                out[tr.bone].0 = quat_slerp(
                    tr.rotations[i.min(rot_n - 1)],
                    tr.rotations[(i + 1).min(rot_n - 1)],
                    frac,
                );
            }
            if trans_n > 0 {
                out[tr.bone].1 = vec3_lerp(
                    tr.translations[i.min(trans_n - 1)],
                    tr.translations[(i + 1).min(trans_n - 1)],
                    frac,
                );
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Shared vector / quaternion / swing-twist helpers
// ---------------------------------------------------------------------------

#[inline]
pub(crate) fn vec3_add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub(crate) fn vec3_sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub(crate) fn vec3_scale(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
pub(crate) fn vec3_lerp(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
pub(crate) fn vec3_dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub(crate) fn vec3_cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub(crate) fn vec3_len(a: [f32; 3]) -> f32 {
    vec3_dot(a, a).sqrt()
}

#[inline]
pub(crate) fn vec3_dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    vec3_len(vec3_sub(a, b))
}

#[inline]
pub(crate) fn vec3_normalize(a: [f32; 3]) -> Option<[f32; 3]> {
    let l = vec3_len(a);
    (l.is_finite() && l > 1e-6).then(|| vec3_scale(a, 1.0 / l))
}

/// Shortest-arc quaternion spherical linear interpolation.
pub(crate) fn quat_slerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let a = quat_normalize(a);
    let mut b = quat_normalize(b);
    let mut d = quat_dot(a, b);
    if d < 0.0 {
        d = -d;
        b = [-b[0], -b[1], -b[2], -b[3]];
    }
    if d > 0.9995 {
        return quat_normalize([
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
            a[3] + (b[3] - a[3]) * t,
        ]);
    }
    let th = d.clamp(-1.0, 1.0).acos();
    let s = th.sin();
    if s.abs() < 1e-8 {
        return a;
    }
    let wa = ((1.0 - t) * th).sin() / s;
    let wb = (t * th).sin() / s;
    quat_normalize([
        a[0] * wa + b[0] * wb,
        a[1] * wa + b[1] * wb,
        a[2] * wa + b[2] * wb,
        a[3] * wa + b[3] * wb,
    ])
}

/// Shortest angular distance between two quaternions in degrees (`0..=180`).
pub(crate) fn quat_angle_deg(a: [f32; 4], b: [f32; 4]) -> f32 {
    let a = quat_normalize(a);
    let mut b = quat_normalize(b);
    if quat_dot(a, b) < 0.0 {
        b = [-b[0], -b[1], -b[2], -b[3]];
    }
    let dx = (a[0] - b[0]) as f64;
    let dy = (a[1] - b[1]) as f64;
    let dz = (a[2] - b[2]) as f64;
    let dw = (a[3] - b[3]) as f64;
    let sx = (a[0] + b[0]) as f64;
    let sy = (a[1] + b[1]) as f64;
    let sz = (a[2] + b[2]) as f64;
    let sw = (a[3] + b[3]) as f64;
    let half_sin = (dx * dx + dy * dy + dz * dz + dw * dw).sqrt();
    let half_cos = (sx * sx + sy * sy + sz * sz + sw * sw).sqrt();
    (4.0 * half_sin.atan2(half_cos)).to_degrees() as f32
}

/// Unit quaternion rotating around unit `axis` by `angle_rad`.
pub(crate) fn quat_from_axis_angle(axis: [f32; 3], angle_rad: f32) -> [f32; 4] {
    let Some(u) = vec3_normalize(axis) else {
        return QUAT_IDENTITY;
    };
    let (s, c) = (0.5 * angle_rad as f64).sin_cos();
    quat_normalize([
        (u[0] as f64 * s) as f32,
        (u[1] as f64 * s) as f32,
        (u[2] as f64 * s) as f32,
        c as f32,
    ])
}

/// Shortest-arc quaternion rotating direction `from` onto `to`.
pub(crate) fn quat_swing(from: [f32; 3], to: [f32; 3]) -> [f32; 4] {
    let norm64 = |a: [f32; 3]| -> Option<[f64; 3]> {
        let (x, y, z) = (a[0] as f64, a[1] as f64, a[2] as f64);
        let l = (x * x + y * y + z * z).sqrt();
        (l.is_finite() && l > 1e-10).then_some([x / l, y / l, z / l])
    };
    let (Some(f), Some(t)) = (norm64(from), norm64(to)) else {
        return QUAT_IDENTITY;
    };
    let d = (f[0] * t[0] + f[1] * t[1] + f[2] * t[2]).clamp(-1.0, 1.0);
    if d > 1.0 - 1e-12 {
        return QUAT_IDENTITY;
    }
    if d < -1.0 + 1e-12 {
        let helper = if f[0].abs() < 0.9 {
            [1.0f64, 0.0, 0.0]
        } else {
            [0.0f64, 1.0, 0.0]
        };
        let ax = [
            f[1] * helper[2] - f[2] * helper[1],
            f[2] * helper[0] - f[0] * helper[2],
            f[0] * helper[1] - f[1] * helper[0],
        ];
        let l = (ax[0] * ax[0] + ax[1] * ax[1] + ax[2] * ax[2]).sqrt();
        if l <= 1e-12 {
            return [0.0, 0.0, 1.0, 0.0];
        }
        return [
            (ax[0] / l) as f32,
            (ax[1] / l) as f32,
            (ax[2] / l) as f32,
            0.0,
        ];
    }
    let cx = f[1] * t[2] - f[2] * t[1];
    let cy = f[2] * t[0] - f[0] * t[2];
    let cz = f[0] * t[1] - f[1] * t[0];
    let w = 1.0 + d;
    let n = (cx * cx + cy * cy + cz * cz + w * w).sqrt();
    if !n.is_finite() || n < 1e-12 {
        return QUAT_IDENTITY;
    }
    [
        (cx / n) as f32,
        (cy / n) as f32,
        (cz / n) as f32,
        (w / n) as f32,
    ]
}

/// Shortest-arc 3x3 rotation matrix rotating direction `from` onto `to`.
pub(crate) fn swing_rotation_mat3(from: [f32; 3], to: [f32; 3]) -> Mat3 {
    quat_to_mat3(quat_swing(from, to))
}

/// Decompose unit quaternion `q` into `(swing, twist, twist_angle_rad)` where
/// `q == quat_mul(swing, twist)` and `twist` is a pure rotation around `axis`.
pub(crate) fn decompose_swing_twist(q: [f32; 4], axis: [f32; 3]) -> ([f32; 4], [f32; 4], f32) {
    let Some(u) = vec3_normalize(axis) else {
        return (quat_normalize(q), QUAT_IDENTITY, 0.0);
    };
    let mut qn = quat_normalize(q);
    if qn[3] < 0.0 {
        qn = [-qn[0], -qn[1], -qn[2], -qn[3]];
    }
    let proj = qn[0] * u[0] + qn[1] * u[1] + qn[2] * u[2];
    let raw_twist = [u[0] * proj, u[1] * proj, u[2] * proj, qn[3]];
    let len2 = raw_twist[0] * raw_twist[0]
        + raw_twist[1] * raw_twist[1]
        + raw_twist[2] * raw_twist[2]
        + raw_twist[3] * raw_twist[3];
    let twist = if len2 < 1e-12 || !len2.is_finite() {
        QUAT_IDENTITY
    } else {
        quat_normalize(raw_twist)
    };
    let swing = quat_normalize(quat_mul(qn, quat_conj(twist)));
    let twist_sin = twist[0] * u[0] + twist[1] * u[1] + twist[2] * u[2];
    let angle = 2.0 * twist_sin.atan2(twist[3]);
    (swing, twist, angle)
}
