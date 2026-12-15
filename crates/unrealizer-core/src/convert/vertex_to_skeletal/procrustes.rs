// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Rigid Procrustes (Horn's unit-quaternion SO(3) solver), joint-center
//! least squares, quaternion/matrix conversions, FK, and LBS evaluation.
//!
//! ## Unrealizer IR Rotation Convention
//! - Internal math here (`Mat3`, world bone transforms, `fit_rigid_horn`,
//!   `solve_joint_center`, `eval_fk` globals) uses standard right-acting
//!   proper rotations (`R * v`, `det(R) == +1`, `R(q1 * q2) == R(q1) * R(q2)`).
//! - Stored `IrSkeleton::bind_rotation` and `IrBoneTrack::rotations` follow
//!   Unrealizer's exporter/reader convention (`export/{gltf,fbx,psk,psa}.rs`,
//!   `assets/{psk,ue2,ue3,ue45}.rs`, `ut2004_port::pose::Rig`):
//!   - Root bone (`i == 0`): unconjugated local quaternion `q_local`.
//!   - Non-root bone (`i > 0`): **conjugated** local quaternion `qconj(q_local)`.

use crate::ir::{IrSkeletalMesh, IrSkeleton};

pub type Mat3 = [[f32; 3]; 3];
pub type Transform3 = (Mat3, [f32; 3]);

pub const MAT3_IDENTITY: Mat3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
pub const QUAT_IDENTITY: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

pub fn mat3_mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut out = [[0.0f32; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = (0..3)
                .map(|k| a[r][k] as f64 * b[k][c] as f64)
                .sum::<f64>() as f32;
        }
    }
    out
}

pub fn mat3_mul_vec(m: &Mat3, v: [f32; 3]) -> [f32; 3] {
    [
        (m[0][0] as f64 * v[0] as f64 + m[0][1] as f64 * v[1] as f64 + m[0][2] as f64 * v[2] as f64)
            as f32,
        (m[1][0] as f64 * v[0] as f64 + m[1][1] as f64 * v[1] as f64 + m[1][2] as f64 * v[2] as f64)
            as f32,
        (m[2][0] as f64 * v[0] as f64 + m[2][1] as f64 * v[1] as f64 + m[2][2] as f64 * v[2] as f64)
            as f32,
    ]
}

pub fn mat3_transpose(m: &Mat3) -> Mat3 {
    [
        [m[0][0], m[1][0], m[2][0]],
        [m[0][1], m[1][1], m[2][1]],
        [m[0][2], m[1][2], m[2][2]],
    ]
}

pub fn mat3_det(m: &Mat3) -> f32 {
    let a = [
        [m[0][0] as f64, m[0][1] as f64, m[0][2] as f64],
        [m[1][0] as f64, m[1][1] as f64, m[1][2] as f64],
        [m[2][0] as f64, m[2][1] as f64, m[2][2] as f64],
    ];
    (a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1])
        - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
        + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0])) as f32
}

pub fn quat_dot(a: [f32; 4], b: [f32; 4]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

pub fn quat_conj(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

pub fn quat_normalize(q: [f32; 4]) -> [f32; 4] {
    let n = (q[0] as f64 * q[0] as f64
        + q[1] as f64 * q[1] as f64
        + q[2] as f64 * q[2] as f64
        + q[3] as f64 * q[3] as f64)
        .sqrt();
    if !n.is_finite() || n < 1e-12 {
        QUAT_IDENTITY
    } else {
        [
            (q[0] as f64 / n) as f32,
            (q[1] as f64 / n) as f32,
            (q[2] as f64 / n) as f32,
            (q[3] as f64 / n) as f32,
        ]
    }
}

pub fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

pub fn quat_to_mat3(q: [f32; 4]) -> Mat3 {
    let q = quat_normalize(q);
    let (x, y, z, w) = (q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64);
    quat_f64_to_mat3([w, x, y, z])
}

fn quat_f64_to_mat3(q_wxyz: [f64; 4]) -> Mat3 {
    let [w, x, y, z] = q_wxyz;
    [
        [
            (1.0 - 2.0 * (y * y + z * z)) as f32,
            (2.0 * (x * y - z * w)) as f32,
            (2.0 * (x * z + y * w)) as f32,
        ],
        [
            (2.0 * (x * y + z * w)) as f32,
            (1.0 - 2.0 * (x * x + z * z)) as f32,
            (2.0 * (y * z - x * w)) as f32,
        ],
        [
            (2.0 * (x * z - y * w)) as f32,
            (2.0 * (y * z + x * w)) as f32,
            (1.0 - 2.0 * (x * x + y * y)) as f32,
        ],
    ]
}

/// Convert a proper 3x3 rotation matrix to unit quaternion `[x, y, z, w]`.
pub fn mat3_to_quat(r: &Mat3) -> [f32; 4] {
    let m = [
        [r[0][0] as f64, r[0][1] as f64, r[0][2] as f64],
        [r[1][0] as f64, r[1][1] as f64, r[1][2] as f64],
        [r[2][0] as f64, r[2][1] as f64, r[2][2] as f64],
    ];
    let trace = m[0][0] + m[1][1] + m[2][2];
    let q = if trace > 0.0 {
        let s = (trace + 1.0).max(0.0).sqrt() * 2.0;
        if s < 1e-12 {
            return QUAT_IDENTITY;
        }
        [
            (m[2][1] - m[1][2]) / s,
            (m[0][2] - m[2][0]) / s,
            (m[1][0] - m[0][1]) / s,
            0.25 * s,
        ]
    } else if m[0][0] >= m[1][1] && m[0][0] >= m[2][2] {
        let s = (1.0 + m[0][0] - m[1][1] - m[2][2]).max(0.0).sqrt() * 2.0;
        if s < 1e-12 {
            return QUAT_IDENTITY;
        }
        [
            0.25 * s,
            (m[0][1] + m[1][0]) / s,
            (m[0][2] + m[2][0]) / s,
            (m[2][1] - m[1][2]) / s,
        ]
    } else if m[1][1] >= m[2][2] {
        let s = (1.0 + m[1][1] - m[0][0] - m[2][2]).max(0.0).sqrt() * 2.0;
        if s < 1e-12 {
            return QUAT_IDENTITY;
        }
        [
            (m[0][1] + m[1][0]) / s,
            0.25 * s,
            (m[1][2] + m[2][1]) / s,
            (m[0][2] - m[2][0]) / s,
        ]
    } else {
        let s = (1.0 + m[2][2] - m[0][0] - m[1][1]).max(0.0).sqrt() * 2.0;
        if s < 1e-12 {
            return QUAT_IDENTITY;
        }
        [
            (m[0][2] + m[2][0]) / s,
            (m[1][2] + m[2][1]) / s,
            0.25 * s,
            (m[1][0] - m[0][1]) / s,
        ]
    };
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if !n.is_finite() || n < 1e-12 {
        QUAT_IDENTITY
    } else {
        [
            (q[0] / n) as f32,
            (q[1] / n) as f32,
            (q[2] / n) as f32,
            (q[3] / n) as f32,
        ]
    }
}

/// Flip quaternion signs along a track so adjacent samples satisfy `dot >= 0`.
pub fn enforce_quat_continuity(quats: &mut [[f32; 4]]) {
    for i in 1..quats.len() {
        if quat_dot(quats[i - 1], quats[i]) < 0.0 {
            quats[i] = [-quats[i][0], -quats[i][1], -quats[i][2], -quats[i][3]];
        }
    }
}

/// Solve Horn's 4x4 Davenport K-matrix eigenvalue problem for a 3x3
/// cross-covariance `S = sum w_i (src_i - p) (dst_i - q)^T`, returning the
/// proper rotation `R` (`det(R) == +1`) maximizing `tr(R * S)`.
fn horn_jacobi_from_covariance(s: &[[f64; 3]; 3]) -> Mat3 {
    let (sxx, sxy, sxz) = (s[0][0], s[0][1], s[0][2]);
    let (syx, syy, syz) = (s[1][0], s[1][1], s[1][2]);
    let (szx, szy, szz) = (s[2][0], s[2][1], s[2][2]);

    let mut a = [
        [sxx + syy + szz, syz - szy, szx - sxz, sxy - syx],
        [syz - szy, sxx - syy - szz, sxy + syx, szx + sxz],
        [szx - sxz, sxy + syx, -sxx + syy - szz, syz + szy],
        [sxy - syx, szx + sxz, syz + szy, -sxx - syy + szz],
    ];
    let mut v = [
        [1.0f64, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];

    for _ in 0..30 {
        let mut max_off = 0.0f64;
        for p in 0..4 {
            for q in (p + 1)..4 {
                let apq = a[p][q];
                max_off = max_off.max(apq.abs());
                if apq.abs() < 1e-15 {
                    continue;
                }
                let tau = (a[q][q] - a[p][p]) / (2.0 * apq);
                let t = if tau >= 0.0 {
                    1.0 / (tau + (1.0 + tau * tau).sqrt())
                } else {
                    -1.0 / (-tau + (1.0 + tau * tau).sqrt())
                };
                let c = 1.0 / (1.0 + t * t).sqrt();
                let sn = t * c;
                a[p][p] -= t * apq;
                a[q][q] += t * apq;
                a[p][q] = 0.0;
                a[q][p] = 0.0;
                #[allow(clippy::needless_range_loop)]
                for r in 0..4 {
                    if r != p && r != q {
                        let arp = a[r][p];
                        let arq = a[r][q];
                        a[r][p] = c * arp - sn * arq;
                        a[p][r] = a[r][p];
                        a[r][q] = sn * arp + c * arq;
                        a[q][r] = a[r][q];
                    }
                }
                for vr in &mut v {
                    let vrp = vr[p];
                    let vrq = vr[q];
                    vr[p] = c * vrp - sn * vrq;
                    vr[q] = sn * vrp + c * vrq;
                }
            }
        }
        if max_off < 1e-15 {
            break;
        }
    }

    let mut best_col = 0usize;
    let mut best_ev = a[0][0];
    for (c, row) in a.iter().enumerate().skip(1) {
        if row[c] > best_ev {
            best_ev = row[c];
            best_col = c;
        }
    }

    let mut q = [
        v[0][best_col],
        v[1][best_col],
        v[2][best_col],
        v[3][best_col],
    ];
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if !n.is_finite() || n < 1e-12 {
        return MAT3_IDENTITY;
    }
    for c in &mut q {
        *c /= n;
    }
    quat_f64_to_mat3(q)
}

/// Weighted Horn Procrustes rigid alignment `(R, t)` with `det(R) == +1`
/// minimizing `sum_i weights[i] * || R * src[i] + t - dst[i] ||^2`.
/// Returns `None` for degenerate inputs (`< 2` valid pairs, zero weight, or
/// zero spatial spread).
pub fn fit_rigid_horn_opt(
    src: &[[f32; 3]],
    dst: &[[f32; 3]],
    weights: &[f32],
) -> Option<Transform3> {
    let n = src.len().min(dst.len()).min(weights.len());
    let mut wsum = 0.0f64;
    let mut valid = 0usize;
    let mut pbar = [0.0f64; 3];
    let mut qbar = [0.0f64; 3];

    for i in 0..n {
        let w = weights[i] as f64;
        let p = src[i];
        let q = dst[i];
        if !w.is_finite()
            || w <= 0.0
            || !p.iter().all(|x| x.is_finite())
            || !q.iter().all(|x| x.is_finite())
        {
            continue;
        }
        wsum += w;
        valid += 1;
        for k in 0..3 {
            pbar[k] += w * p[k] as f64;
            qbar[k] += w * q[k] as f64;
        }
    }
    if valid < 2 || !wsum.is_finite() || wsum <= 1e-12 {
        return None;
    }
    for k in 0..3 {
        pbar[k] /= wsum;
        qbar[k] /= wsum;
    }

    let mut s = [[0.0f64; 3]; 3];
    let mut spread = 0.0f64;
    for i in 0..n {
        let w = weights[i] as f64;
        let p = src[i];
        let q = dst[i];
        if !w.is_finite()
            || w <= 0.0
            || !p.iter().all(|x| x.is_finite())
            || !q.iter().all(|x| x.is_finite())
        {
            continue;
        }
        let dp = [
            p[0] as f64 - pbar[0],
            p[1] as f64 - pbar[1],
            p[2] as f64 - pbar[2],
        ];
        let dq = [
            q[0] as f64 - qbar[0],
            q[1] as f64 - qbar[1],
            q[2] as f64 - qbar[2],
        ];
        spread += w * (dp[0] * dp[0] + dp[1] * dp[1] + dp[2] * dp[2]);
        for r in 0..3 {
            for c in 0..3 {
                s[r][c] += w * dp[r] * dq[c];
            }
        }
    }
    if !spread.is_finite() || spread <= 1e-10 {
        return None;
    }

    let r_mat = horn_jacobi_from_covariance(&s);
    let mut t = [0.0f32; 3];
    for r in 0..3 {
        let rp: f64 = (0..3).map(|c| r_mat[r][c] as f64 * pbar[c]).sum();
        t[r] = (qbar[r] - rp) as f32;
    }
    if !t.iter().all(|x| x.is_finite()) {
        return None;
    }
    Some((r_mat, t))
}

/// Weighted Horn Procrustes rigid alignment `(R, t)` with `det(R) == +1`,
/// falling back gracefully to centroid translation + identity rotation on
/// degenerate/single-point inputs.
pub fn fit_rigid_horn(src: &[[f32; 3]], dst: &[[f32; 3]], weights: &[f32]) -> Transform3 {
    if let Some(rt) = fit_rigid_horn_opt(src, dst, weights) {
        return rt;
    }
    let n = src.len().min(dst.len()).min(weights.len());
    let mut wsum = 0.0f64;
    let mut pbar = [0.0f64; 3];
    let mut qbar = [0.0f64; 3];
    for i in 0..n {
        let w = weights[i] as f64;
        if w.is_finite()
            && w > 0.0
            && src[i].iter().all(|x| x.is_finite())
            && dst[i].iter().all(|x| x.is_finite())
        {
            wsum += w;
            for k in 0..3 {
                pbar[k] += w * src[i][k] as f64;
                qbar[k] += w * dst[i][k] as f64;
            }
        }
    }
    if wsum > 1e-12 {
        let t = [
            ((qbar[0] - pbar[0]) / wsum) as f32,
            ((qbar[1] - pbar[1]) / wsum) as f32,
            ((qbar[2] - pbar[2]) / wsum) as f32,
        ];
        (MAT3_IDENTITY, t)
    } else {
        (MAT3_IDENTITY, [0.0, 0.0, 0.0])
    }
}

/// Weighted similarity Horn Procrustes `(scale, R, t)` minimizing
/// `sum_i weights[i] * || scale * (R * src[i]) + t - dst[i] ||^2`.
pub fn fit_similarity_horn_opt(
    src: &[[f32; 3]],
    dst: &[[f32; 3]],
    weights: &[f32],
) -> Option<(f32, Mat3, [f32; 3])> {
    let n = src.len().min(dst.len()).min(weights.len());
    let mut wsum = 0.0f64;
    let mut valid = 0usize;
    let mut pbar = [0.0f64; 3];
    let mut qbar = [0.0f64; 3];
    for i in 0..n {
        let w = weights[i] as f64;
        if w.is_finite()
            && w > 0.0
            && src[i].iter().all(|x| x.is_finite())
            && dst[i].iter().all(|x| x.is_finite())
        {
            wsum += w;
            valid += 1;
            for k in 0..3 {
                pbar[k] += w * src[i][k] as f64;
                qbar[k] += w * dst[i][k] as f64;
            }
        }
    }
    if valid < 3 || wsum <= 1e-12 {
        return None;
    }
    for k in 0..3 {
        pbar[k] /= wsum;
        qbar[k] /= wsum;
    }
    let mut s = [[0.0f64; 3]; 3];
    let mut spread_src = 0.0f64;
    let mut spread_dst = 0.0f64;
    for i in 0..n {
        let w = weights[i] as f64;
        if !(w.is_finite()
            && w > 0.0
            && src[i].iter().all(|x| x.is_finite())
            && dst[i].iter().all(|x| x.is_finite()))
        {
            continue;
        }
        let dp = [
            src[i][0] as f64 - pbar[0],
            src[i][1] as f64 - pbar[1],
            src[i][2] as f64 - pbar[2],
        ];
        let dq = [
            dst[i][0] as f64 - qbar[0],
            dst[i][1] as f64 - qbar[1],
            dst[i][2] as f64 - qbar[2],
        ];
        spread_src += w * (dp[0] * dp[0] + dp[1] * dp[1] + dp[2] * dp[2]);
        spread_dst += w * (dq[0] * dq[0] + dq[1] * dq[1] + dq[2] * dq[2]);
        for r in 0..3 {
            for c in 0..3 {
                s[r][c] += w * dp[r] * dq[c];
            }
        }
    }
    if spread_src <= 1e-10 || spread_dst <= 1e-10 {
        return None;
    }
    let r_mat = horn_jacobi_from_covariance(&s);
    // Exact optimal scale = tr(R * S) / spread_src (fallback to RMS ratio).
    let mut tr_rs = 0.0f64;
    for r in 0..3 {
        for c in 0..3 {
            tr_rs += r_mat[r][c] as f64 * s[c][r];
        }
    }
    let scale = if tr_rs > 1e-10 {
        tr_rs / spread_src
    } else {
        (spread_dst / spread_src).sqrt()
    };
    let mut t = [0.0f32; 3];
    for r in 0..3 {
        let rp: f64 = (0..3).map(|c| r_mat[r][c] as f64 * pbar[c]).sum();
        t[r] = (qbar[r] - scale * rp) as f32;
    }
    Some((scale as f32, r_mat, t))
}

/// Pinned-pivot Horn rotation minimizing
/// `sum_i w_i || R (src_i - pivot_src) + pivot_dst - dst_i ||^2`
/// with optional prior matrix regularization `prior_weight * R_prior`.
pub fn fit_rotation_horn_pinned(
    src: &[[f32; 3]],
    dst: &[[f32; 3]],
    weights: &[f32],
    pivot_src: [f32; 3],
    pivot_dst: [f32; 3],
    prior_rot: Option<(&Mat3, f64)>,
) -> Mat3 {
    let n = src.len().min(dst.len()).min(weights.len());
    let mut s = [[0.0f64; 3]; 3];
    let mut spread = 0.0f64;
    for i in 0..n {
        let w = weights[i] as f64;
        if !(w.is_finite()
            && w > 0.0
            && src[i].iter().all(|x| x.is_finite())
            && dst[i].iter().all(|x| x.is_finite()))
        {
            continue;
        }
        let dp = [
            src[i][0] as f64 - pivot_src[0] as f64,
            src[i][1] as f64 - pivot_src[1] as f64,
            src[i][2] as f64 - pivot_src[2] as f64,
        ];
        let dq = [
            dst[i][0] as f64 - pivot_dst[0] as f64,
            dst[i][1] as f64 - pivot_dst[1] as f64,
            dst[i][2] as f64 - pivot_dst[2] as f64,
        ];
        spread += w * (dp[0] * dp[0] + dp[1] * dp[1] + dp[2] * dp[2]);
        for r in 0..3 {
            for c in 0..3 {
                s[r][c] += w * dp[r] * dq[c];
            }
        }
    }
    if let Some((rp, reg)) = prior_rot {
        if reg > 0.0 {
            let eff = reg * spread.max(1.0);
            for r in 0..3 {
                for c in 0..3 {
                    // Add eff * rp^T because horn_jacobi maximizes tr(R * S) = sum R[r,c] S[c,r].
                    s[c][r] += eff * rp[r][c] as f64;
                }
            }
        }
    }
    if spread <= 1e-10 && prior_rot.is_none() {
        return MAT3_IDENTITY;
    }
    horn_jacobi_from_covariance(&s)
}

/// Solve least-squares relative-motion joint center `c`:
/// `min_c sum_f || (R_a(f) - R_b(f)) c + (t_a(f) - t_b(f)) ||^2`
/// with small Tikhonov regularization.
pub fn solve_joint_center(ra: &[Transform3], rb: &[Transform3]) -> [f32; 3] {
    solve_joint_center_with_prior(ra, rb, None)
}

/// Same as [`solve_joint_center`] with an optional geometric prior `c_prior`
/// that regularizes nullspace directions (such as pure 1-DOF hinge axes).
pub fn solve_joint_center_with_prior(
    ra: &[Transform3],
    rb: &[Transform3],
    prior: Option<[f32; 3]>,
) -> [f32; 3] {
    let f_count = ra.len().min(rb.len());
    if f_count == 0 {
        return prior.unwrap_or([0.0; 3]);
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
    let lambda = (trace * 1e-6).max(1e-6);
    let c0 = prior.unwrap_or([0.0; 3]);
    for i in 0..3 {
        ata[i][i] += lambda;
        rhs[i] += lambda * c0[i] as f64;
    }
    solve_3x3_f64(ata, rhs).unwrap_or(c0)
}

/// Solve `3x3` linear system `a * x = b` via Gaussian elimination with partial pivoting.
pub(crate) fn solve_3x3_f64(mut a: [[f64; 3]; 3], mut b: [f64; 3]) -> Option<[f32; 3]> {
    for i in 0..3 {
        let mut pivot = i;
        let mut best = a[i][i].abs();
        for (r, row) in a.iter().enumerate().skip(i + 1) {
            if row[i].abs() > best {
                best = row[i].abs();
                pivot = r;
            }
        }
        if !best.is_finite() || best <= 1e-14 {
            return None;
        }
        if pivot != i {
            a.swap(i, pivot);
            b.swap(i, pivot);
        }
        let inv = 1.0 / a[i][i];
        #[allow(clippy::needless_range_loop)]
        for r in (i + 1)..3 {
            let factor = a[r][i] * inv;
            a[r][i] = 0.0;
            for c in (i + 1)..3 {
                a[r][c] -= factor * a[i][c];
            }
            b[r] -= factor * b[i];
        }
    }
    let mut x = [0.0f64; 3];
    for i in (0..3).rev() {
        let mut acc = b[i];
        for c in (i + 1)..3 {
            acc -= a[i][c] * x[c];
        }
        x[i] = acc / a[i][i];
        if !x[i].is_finite() {
            return None;
        }
    }
    Some([x[0] as f32, x[1] as f32, x[2] as f32])
}

/// Detect whether `mesh` stores non-root `bind_rotation`s conjugated
/// (`LegacyUnreal`, used by PSK/UE2/UE3/UE45) or unconjugated (`Standard`).
pub fn detect_legacy_unreal_convention(mesh: &IrSkeletalMesh) -> bool {
    let score = |legacy: bool| -> Option<f32> {
        let g = eval_fk_with_convention(&mesh.skeleton, None, legacy);
        let mut total = 0.0f32;
        let mut count = 0usize;
        for v in mesh.vertices.iter().step_by(7) {
            let Some(inf) = v.influences.first() else {
                continue;
            };
            let Some(&(_, bt)) = g.get(inf.bone as usize) else {
                continue;
            };
            let dx = v.position[0] - bt[0];
            let dy = v.position[1] - bt[1];
            let dz = v.position[2] - bt[2];
            total += (dx * dx + dy * dy + dz * dz).sqrt();
            count += 1;
        }
        (count > 0).then(|| total / count as f32)
    };
    matches!((score(false), score(true)), (Some(std_s), Some(leg_s)) if leg_s + 1e-4 < std_s)
}

/// Evaluate world bone transforms `(R, t)` from `skeleton` (and optional local
/// `(quat, translation)` overrides) using Unrealizer's IR convention (`i == 0`
/// unconjugated, `i > 0` conjugated).
pub fn eval_fk(
    skeleton: &IrSkeleton,
    locals: Option<&[([f32; 4], [f32; 3])]>,
) -> Vec<Transform3> {
    eval_fk_with_convention(skeleton, locals, true)
}

/// Evaluate world bone transforms `(R, t)` with selectable child conjugation.
pub fn eval_fk_with_convention(
    skeleton: &IrSkeleton,
    locals: Option<&[([f32; 4], [f32; 3])]>,
    legacy_unreal: bool,
) -> Vec<Transform3> {
    let n = skeleton.bones.len();
    let mut globals: Vec<Transform3> = Vec::with_capacity(n);
    for (i, bone) in skeleton.bones.iter().enumerate() {
        let (q_raw, t_loc) = locals
            .and_then(|arr| arr.get(i).copied())
            .unwrap_or((bone.bind_rotation, bone.bind_translation));
        let q = if legacy_unreal && i > 0 {
            quat_conj(q_raw)
        } else {
            q_raw
        };
        let r_loc = quat_to_mat3(q);
        let parent = bone.parent;
        if parent >= 0 && (parent as usize) < globals.len() {
            let (rp, tp) = globals[parent as usize];
            let r_w = mat3_mul(&rp, &r_loc);
            let off = mat3_mul_vec(&rp, t_loc);
            let t_w = [tp[0] + off[0], tp[1] + off[1], tp[2] + off[2]];
            globals.push((r_w, t_w));
        } else {
            globals.push((r_loc, t_loc));
        }
    }
    globals
}

/// Compute skinning delta transforms `M_pose[b] * M_bind[b]^{-1}`.
pub fn skin_deltas(bind_globals: &[Transform3], pose_globals: &[Transform3]) -> Vec<Transform3> {
    bind_globals
        .iter()
        .zip(pose_globals)
        .map(|(&(rb, tb), &(rp, tp))| {
            let r_delta = mat3_mul(&rp, &mat3_transpose(&rb));
            let r_tb = mat3_mul_vec(&r_delta, tb);
            let t_delta = [tp[0] - r_tb[0], tp[1] - r_tb[1], tp[2] - r_tb[2]];
            (r_delta, t_delta)
        })
        .collect()
}

/// Evaluate Linear Blend Skinning on `bind_positions` with sparse `(bone, weight)`
/// influences.
pub fn eval_lbs(
    bind_positions: &[[f32; 3]],
    influences: &[Vec<(usize, f32)>],
    bind_globals: &[Transform3],
    pose_globals: &[Transform3],
) -> Vec<[f32; 3]> {
    let deltas = skin_deltas(bind_globals, pose_globals);
    let mut out = Vec::with_capacity(bind_positions.len());
    for (p, infs) in bind_positions.iter().zip(influences) {
        if infs.is_empty() {
            out.push(*p);
            continue;
        }
        let mut acc = [0.0f32; 3];
        let mut wsum = 0.0f32;
        for &(b, w) in infs {
            if let Some(&(rd, td)) = deltas.get(b) {
                if w > 0.0 {
                    let tp = mat3_mul_vec(&rd, *p);
                    acc[0] += w * (tp[0] + td[0]);
                    acc[1] += w * (tp[1] + td[1]);
                    acc[2] += w * (tp[2] + td[2]);
                    wsum += w;
                }
            }
        }
        if wsum > 1e-6 {
            let inv = 1.0 / wsum;
            out.push([acc[0] * inv, acc[1] * inv, acc[2] * inv]);
        } else {
            out.push(*p);
        }
    }
    out
}

/// Evaluate Linear Blend Skinning directly on an [`IrSkeletalMesh`]'s bind vertices.
pub fn eval_lbs_mesh(
    mesh: &IrSkeletalMesh,
    bind_globals: &[Transform3],
    pose_globals: &[Transform3],
) -> Vec<[f32; 3]> {
    let deltas = skin_deltas(bind_globals, pose_globals);
    mesh.vertices
        .iter()
        .map(|v| {
            if v.influences.is_empty() {
                return v.position;
            }
            let mut acc = [0.0f32; 3];
            let mut wsum = 0.0f32;
            for inf in &v.influences {
                if let Some(&(rd, td)) = deltas.get(inf.bone as usize) {
                    if inf.weight > 0.0 {
                        let tp = mat3_mul_vec(&rd, v.position);
                        acc[0] += inf.weight * (tp[0] + td[0]);
                        acc[1] += inf.weight * (tp[1] + td[1]);
                        acc[2] += inf.weight * (tp[2] + td[2]);
                        wsum += inf.weight;
                    }
                }
            }
            if wsum > 1e-6 {
                let inv = 1.0 / wsum;
                [acc[0] * inv, acc[1] * inv, acc[2] * inv]
            } else {
                v.position
            }
        })
        .collect()
}

/// Closest point to 2D point `p` on 2D triangle `(a, b, c)`: returns
/// `(barycentric [w0, w1, w2], squared_2d_distance)`.
pub(crate) fn closest_pt_uv_tri(
    p: [f32; 2],
    a: [f32; 2],
    b: [f32; 2],
    c: [f32; 2],
) -> ([f32; 3], f32) {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let ac = [c[0] - a[0], c[1] - a[1]];
    let ap = [p[0] - a[0], p[1] - a[1]];
    let d1 = ab[0] * ap[0] + ab[1] * ap[1];
    let d2 = ac[0] * ap[0] + ac[1] * ap[1];
    let eval = |w: [f32; 3]| -> ([f32; 3], f32) {
        let qx = w[0] * a[0] + w[1] * b[0] + w[2] * c[0];
        let qy = w[0] * a[1] + w[1] * b[1] + w[2] * c[1];
        (w, (p[0] - qx).powi(2) + (p[1] - qy).powi(2))
    };
    if d1 <= 0.0 && d2 <= 0.0 {
        return eval([1.0, 0.0, 0.0]);
    }
    let bp = [p[0] - b[0], p[1] - b[1]];
    let d3 = ab[0] * bp[0] + ab[1] * bp[1];
    let d4 = ac[0] * bp[0] + ac[1] * bp[1];
    if d3 >= 0.0 && d4 <= d3 {
        return eval([0.0, 1.0, 0.0]);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3).max(1e-12);
        return eval([1.0 - v, v, 0.0]);
    }
    let cp = [p[0] - c[0], p[1] - c[1]];
    let d5 = ab[0] * cp[0] + ab[1] * cp[1];
    let d6 = ac[0] * cp[0] + ac[1] * cp[1];
    if d6 >= 0.0 && d5 <= d6 {
        return eval([0.0, 0.0, 1.0]);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6).max(1e-12);
        return eval([1.0 - w, 0.0, w]);
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6)).max(1e-12);
        return eval([0.0, 1.0 - w, w]);
    }
    let denom = va + vb + vc;
    if !denom.is_finite() || denom <= 1e-12 {
        let da = (p[0] - a[0]).powi(2) + (p[1] - a[1]).powi(2);
        let db = (p[0] - b[0]).powi(2) + (p[1] - b[1]).powi(2);
        let dc = (p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2);
        return if da <= db && da <= dc {
            ([1.0, 0.0, 0.0], da)
        } else if db <= dc {
            ([0.0, 1.0, 0.0], db)
        } else {
            ([0.0, 0.0, 1.0], dc)
        };
    }
    let v = (vb / denom).clamp(0.0, 1.0);
    let w = (vc / denom).clamp(0.0, 1.0 - v);
    eval([1.0 - v - w, v, w])
}

/// Closest point to 3D point `p` on 3D triangle `(a, b, c)`: returns
/// `(barycentric [w0, w1, w2], squared_3d_distance)`.
pub(crate) fn closest_pt_3d_tri(
    p: [f32; 3],
    a: [f32; 3],
    b: [f32; 3],
    c: [f32; 3],
) -> ([f32; 3], f32) {
    let sub3 = |u: [f32; 3], v: [f32; 3]| [u[0] - v[0], u[1] - v[1], u[2] - v[2]];
    let dot3 = |u: [f32; 3], v: [f32; 3]| u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
    let ab = sub3(b, a);
    let ac = sub3(c, a);
    let ap = sub3(p, a);
    let d1 = dot3(ab, ap);
    let d2 = dot3(ac, ap);
    let eval = |w: [f32; 3]| -> ([f32; 3], f32) {
        let q = [
            w[0] * a[0] + w[1] * b[0] + w[2] * c[0],
            w[0] * a[1] + w[1] * b[1] + w[2] * c[1],
            w[0] * a[2] + w[1] * b[2] + w[2] * c[2],
        ];
        let d = sub3(p, q);
        (w, dot3(d, d))
    };
    if d1 <= 0.0 && d2 <= 0.0 {
        return eval([1.0, 0.0, 0.0]);
    }
    let bp = sub3(p, b);
    let d3 = dot3(ab, bp);
    let d4 = dot3(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return eval([0.0, 1.0, 0.0]);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3).max(1e-12);
        return eval([1.0 - v, v, 0.0]);
    }
    let cp = sub3(p, c);
    let d5 = dot3(ab, cp);
    let d6 = dot3(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return eval([0.0, 0.0, 1.0]);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6).max(1e-12);
        return eval([1.0 - w, 0.0, w]);
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6)).max(1e-12);
        return eval([0.0, 1.0 - w, w]);
    }
    let denom = va + vb + vc;
    if !denom.is_finite() || denom <= 1e-12 {
        let da = dot3(ap, ap);
        let db = dot3(bp, bp);
        let dc = dot3(cp, cp);
        return if da <= db && da <= dc {
            ([1.0, 0.0, 0.0], da)
        } else if db <= dc {
            ([0.0, 1.0, 0.0], db)
        } else {
            ([0.0, 0.0, 1.0], dc)
        };
    }
    let v = (vb / denom).clamp(0.0, 1.0);
    let w = (vc / denom).clamp(0.0, 1.0 - v);
    eval([1.0 - v - w, v, w])
}
