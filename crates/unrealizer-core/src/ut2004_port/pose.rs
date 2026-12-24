// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Exact forward kinematics and linear-blend skinning for UE2 skeletal meshes
//! in UT2004 pawn space.
//!
//! Convention (UE2 / ActorX):
//! - Every bone stores its Standard IR local rotation unconjugated (`SkeletonConvention::Standard`).
//!   (`quat_to_mat(q).T`, matching Unreal's `FQuatToFCoordsFast`).
//! - Pawn space is what the engine draws relative to the pawn center:
//!   `p = RotOrigin * (MeshScale * (v - MeshOrigin))`.

use crate::ir::mesh::LegacyMeshPlacement;
use crate::ir::{IrAnimSequence, IrSkeletalMesh};

pub type V3 = [f32; 3];
/// Quaternion `[x, y, z, w]`.
pub type Q = [f32; 4];

pub const Q_IDENTITY: Q = [0.0, 0.0, 0.0, 1.0];

pub fn qmul(a: Q, b: Q) -> Q {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

pub fn qconj(q: Q) -> Q {
    [-q[0], -q[1], -q[2], q[3]]
}

pub fn qdot(a: Q, b: Q) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

pub fn qnorm(q: Q) -> Q {
    let n = qdot(q, q).sqrt();
    if !n.is_finite() || n < 1e-12 {
        Q_IDENTITY
    } else {
        [q[0] / n, q[1] / n, q[2] / n, q[3] / n]
    }
}

pub fn qrot(q: Q, v: V3) -> V3 {
    let u = [q[0], q[1], q[2]];
    let t = scale(cross(u, v), 2.0);
    add(add(v, scale(t, q[3])), cross(u, t))
}

pub fn qslerp(a: Q, b: Q, t: f32) -> Q {
    let mut d = qdot(a, b);
    let b = if d < 0.0 {
        d = -d;
        [-b[0], -b[1], -b[2], -b[3]]
    } else {
        b
    };
    if d > 0.9995 {
        return qnorm([
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
            a[3] + (b[3] - a[3]) * t,
        ]);
    }
    let th = d.clamp(-1.0, 1.0).acos();
    let s = th.sin();
    let (wa, wb) = (((1.0 - t) * th).sin() / s, (t * th).sin() / s);
    [
        a[0] * wa + b[0] * wb,
        a[1] * wa + b[1] * wb,
        a[2] * wa + b[2] * wb,
        a[3] * wa + b[3] * wb,
    ]
}

/// Shortest angular distance between two orientations, in degrees (`0..=180`).
pub fn qangle_deg(a: Q, b: Q) -> f32 {
    let d = qdot(qnorm(a), qnorm(b)).abs().clamp(0.0, 1.0);
    2.0 * d.acos().to_degrees()
}

pub fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

pub fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub fn scale(a: V3, s: f32) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

pub fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub fn len(a: V3) -> f32 {
    dot(a, a).sqrt()
}

pub fn normalize(a: V3) -> Option<V3> {
    let l = len(a);
    (l.is_finite() && l > 1e-6).then(|| scale(a, 1.0 / l))
}

/// Unreal rotator `(pitch, yaw, roll)` in 65536ths of a turn as a quaternion
/// (`FRotationMatrix` order: roll about X, then pitch about Y, then yaw about Z).
pub fn rotator_quat(r: [i32; 3]) -> Q {
    let k = std::f32::consts::TAU / 65536.0;
    let axis = |ax: V3, ang: f32| -> Q {
        let (s, c) = (ang * 0.5).sin_cos();
        [ax[0] * s, ax[1] * s, ax[2] * s, c]
    };
    // UE2 `FRotationMatrix`: +pitch rotates +X -> +Z (i.e. -pitch about +Y),
    // +roll rotates +Y -> -Z (i.e. -roll about +X, right-hand rule).
    let roll = axis([1.0, 0.0, 0.0], -(r[2] as f32) * k);
    let pitch = axis([0.0, 1.0, 0.0], -(r[0] as f32) * k);
    let yaw = axis([0.0, 0.0, 1.0], r[1] as f32 * k);
    qnorm(qmul(yaw, qmul(pitch, roll)))
}

/// Rigid transform (rotation + translation).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Xf {
    pub q: Q,
    pub t: V3,
}

impl Xf {
    pub const IDENTITY: Xf = Xf {
        q: Q_IDENTITY,
        t: [0.0; 3],
    };

    pub fn apply(&self, v: V3) -> V3 {
        add(qrot(self.q, v), self.t)
    }

    pub fn mul(&self, child: &Xf) -> Xf {
        Xf {
            q: qnorm(qmul(self.q, child.q)),
            t: self.apply(child.t),
        }
    }

    pub fn inverse(&self) -> Xf {
        let qi = qconj(self.q);
        Xf {
            q: qi,
            t: scale(qrot(qi, self.t), -1.0),
        }
    }
}

/// Global bone transforms (mesh space) from per-bone local `(q, t)` in
/// Standard IR convention (every bone stores its unconjugated local rotation).
pub fn fk(parents: &[i32], locals: &[(Q, V3)]) -> Vec<Xf> {
    // Most rigs are already parent-first. Walk exceptional chains iteratively
    // so a deep or cyclic hierarchy cannot overflow the stack.
    if parents
        .iter()
        .enumerate()
        .any(|(i, &p)| p >= 0 && p as usize > i)
    {
        let mut g = vec![Xf::IDENTITY; locals.len()];
        let mut visited = vec![false; locals.len()];
        let mut chain = Vec::new();
        for start in 0..locals.len() {
            let mut i = start;
            while i < locals.len() && !visited[i] {
                visited[i] = true;
                chain.push(i);
                i = parents.get(i).copied().unwrap_or(-1) as usize;
            }
            // An invalid parent or an unfinished cycle contributes identity.
            let mut parent = g.get(i).copied().unwrap_or(Xf::IDENTITY);
            while let Some(b) = chain.pop() {
                let (q, t) = locals[b];
                parent = parent.mul(&Xf { q: qnorm(q), t });
                g[b] = parent;
            }
        }
        return g;
    }
    let mut g: Vec<Xf> = Vec::with_capacity(locals.len());
    for (i, (q, t)) in locals.iter().enumerate() {
        let local = Xf {
            q: qnorm(*q),
            t: *t,
        };
        let p = parents.get(i).copied().unwrap_or(-1);
        let glob = if i == 0 || p < 0 || p as usize >= g.len() {
            local
        } else {
            g[p as usize].mul(&local)
        };
        g.push(glob);
    }
    g
}

/// UE2 mesh-to-pawn transform: `p = RotOrigin * (MeshScale * (v - MeshOrigin))`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PawnXf {
    pub scale: V3,
    pub origin: V3,
    pub rot: Q,
}

impl Default for PawnXf {
    fn default() -> Self {
        PawnXf {
            scale: [1.0, 1.0, 1.0],
            origin: [0.0, 0.0, 0.0],
            rot: Q_IDENTITY,
        }
    }
}

impl PawnXf {
    pub fn from_placement(p: Option<LegacyMeshPlacement>) -> Self {
        match p {
            Some(p) => PawnXf {
                scale: p.scale,
                origin: p.origin,
                rot: rotator_quat(p.rotation),
            },
            None => Self::default(),
        }
    }

    pub fn apply(&self, v: V3) -> V3 {
        let d = sub(v, self.origin);
        qrot(
            self.rot,
            [
                d[0] * self.scale[0],
                d[1] * self.scale[1],
                d[2] * self.scale[2],
            ],
        )
    }

    /// Map a pawn-space delta vector back into mesh space.
    pub fn inverse_delta(&self, pawn_delta: V3) -> V3 {
        let unrot = qrot(qconj(self.rot), pawn_delta);
        [
            if self.scale[0].abs() > 1e-8 {
                unrot[0] / self.scale[0]
            } else {
                0.0
            },
            if self.scale[1].abs() > 1e-8 {
                unrot[1] / self.scale[1]
            } else {
                0.0
            },
            if self.scale[2].abs() > 1e-8 {
                unrot[2] / self.scale[2]
            } else {
                0.0
            },
        ]
    }

    pub fn rotate(&self, q: Q) -> Q {
        qnorm(qmul(self.rot, q))
    }
}

/// Precomputed bind-pose skeleton and pawn-space transform for posing and
/// skinning a UE2 skeletal mesh.
pub struct Rig<'a> {
    pub mesh: &'a IrSkeletalMesh,
    pub parents: Vec<i32>,
    pub bind_local: Vec<(Q, V3)>,
    pub bind_global: Vec<Xf>,
    pub bind_inv: Vec<Xf>,
    pub to_pawn: PawnXf,
}

impl<'a> Rig<'a> {
    pub fn new(mesh: &'a IrSkeletalMesh) -> Self {
        Self::with_placement(mesh, mesh.legacy_placement)
    }

    pub fn with_placement(
        mesh: &'a IrSkeletalMesh,
        placement: Option<LegacyMeshPlacement>,
    ) -> Self {
        let bones = &mesh.skeleton.bones;
        let parents: Vec<i32> = bones.iter().map(|b| b.parent).collect();
        let bind_local: Vec<(Q, V3)> = bones
            .iter()
            .map(|b| (b.bind_rotation, b.bind_translation))
            .collect();
        let bind_global = fk(&parents, &bind_local);
        let bind_inv = bind_global.iter().map(Xf::inverse).collect();
        Rig {
            mesh,
            parents,
            bind_local,
            bind_global,
            bind_inv,
            to_pawn: PawnXf::from_placement(placement),
        }
    }

    pub fn bone(&self, name: &str) -> Option<usize> {
        self.mesh
            .skeleton
            .bones
            .iter()
            .position(|b| b.name.eq_ignore_ascii_case(name))
    }

    /// Find the first matching bone index from a list of candidate aliases.
    pub fn bone_any(&self, names: &[&str]) -> Option<usize> {
        names.iter().find_map(|n| self.bone(n))
    }

    /// Local transforms of every bone at `frame` of `seq` (linear/slerp key sampling).
    pub fn locals_at(&self, seq: &IrAnimSequence, frame: f32) -> Vec<(Q, V3)> {
        let mut out = self.bind_local.clone();
        let t = frame / seq.rate.max(0.001);
        for tr in &seq.tracks {
            if tr.bone >= out.len() || tr.times.is_empty() {
                continue;
            }
            let n = tr.times.len();
            let (i0, i1, f) = if n == 1 || t <= tr.times[0] {
                (0, 0, 0.0)
            } else if t >= tr.times[n - 1] {
                (n - 1, n - 1, 0.0)
            } else {
                let k = tr.times.partition_point(|x| *x <= t).max(1);
                let (a, b) = (tr.times[k - 1], tr.times[k]);
                (k - 1, k, if b > a { (t - a) / (b - a) } else { 0.0 })
            };
            if !tr.rotations.is_empty() {
                let r0 = tr.rotations[i0.min(tr.rotations.len() - 1)];
                let r1 = tr.rotations[i1.min(tr.rotations.len() - 1)];
                out[tr.bone].0 = qslerp(r0, r1, f);
            }
            if !tr.translations.is_empty() {
                let p0 = tr.translations[i0.min(tr.translations.len() - 1)];
                let p1 = tr.translations[i1.min(tr.translations.len() - 1)];
                out[tr.bone].1 = add(p0, scale(sub(p1, p0), f));
            }
        }
        out
    }

    pub fn globals_at(&self, seq: Option<&IrAnimSequence>, frame: f32) -> Vec<Xf> {
        match seq {
            Some(s) => fk(&self.parents, &self.locals_at(s, frame)),
            None => self.bind_global.clone(),
        }
    }

    /// Skinned vertex positions in mesh space (before `PawnXf`).
    pub fn skin_mesh(&self, globals: &[Xf], stride: usize) -> Vec<V3> {
        let skin: Vec<Xf> = globals
            .iter()
            .zip(&self.bind_inv)
            .map(|(g, bi)| g.mul(bi))
            .collect();
        self.mesh
            .vertices
            .iter()
            .step_by(stride.max(1))
            .map(|v| {
                let mut acc = [0.0f32; 3];
                let mut wsum = 0.0;
                for inf in &v.influences {
                    if let Some(x) = skin.get(inf.bone as usize) {
                        acc = add(acc, scale(x.apply(v.position), inf.weight));
                        wsum += inf.weight;
                    }
                }
                if wsum > 1e-6 {
                    scale(acc, 1.0 / wsum)
                } else {
                    v.position
                }
            })
            .collect()
    }

    /// Skinned vertex positions in pawn space. `stride` > 1 subsamples vertices.
    pub fn skin_pawn(&self, globals: &[Xf], stride: usize) -> Vec<V3> {
        self.skin_mesh(globals, stride)
            .into_iter()
            .map(|p| self.to_pawn.apply(p))
            .collect()
    }

    /// Bone origin in pawn space.
    pub fn bone_pawn(&self, globals: &[Xf], i: usize) -> V3 {
        self.to_pawn.apply(globals[i].t)
    }

    /// Bone orientation in pawn space.
    pub fn bone_rot_pawn(&self, globals: &[Xf], i: usize) -> Q {
        self.to_pawn.rotate(globals[i].q)
    }
}

pub fn bounds(points: &[V3]) -> (V3, V3) {
    if points.is_empty() {
        return ([0.0; 3], [0.0; 3]);
    }
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in points {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    (lo, hi)
}

/// Robust low point: the 0.2% lowest-Z vertex (ignores a stray outlier vertex).
pub fn floor_z(points: &[V3]) -> f32 {
    let mut z: Vec<f32> = points
        .iter()
        .map(|p| p[2])
        .filter(|v| v.is_finite())
        .collect();
    if z.is_empty() {
        return 0.0;
    }
    z.sort_by(|a, b| a.total_cmp(b));
    z[(z.len() / 500).min(z.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{IrBone, IrInfluence, IrVertex};

    #[test]
    fn quat_rotation_and_inverse_roundtrip() {
        let q = rotator_quat([0, 16384, 0]);
        let v = qrot(q, [1.0, 0.0, 0.0]);
        assert!((v[1] - 1.0).abs() < 1e-5, "{v:?}");
        let x = Xf {
            q,
            t: [1.0, 2.0, 3.0],
        };
        let p = x.inverse().apply(x.apply([4.0, 5.0, 6.0]));
        assert!(len(sub(p, [4.0, 5.0, 6.0])) < 1e-4);
    }

    #[test]
    fn rotator_quat_matches_ir_rotator_axes() {
        let cases: [[i32; 3]; 4] = [
            [0, 0, 16384],
            [16384, 0, 0],
            [0, 16384, 0],
            [4096, -8192, 12288],
        ];
        let vs: [V3; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.3, -0.5, 0.8]];
        for c in cases {
            let axes = crate::ir::math::rotator_axes(c[0], c[1], c[2]);
            for v in vs {
                let a = qrot(rotator_quat(c), v);
                let b = crate::ir::math::rotate_by_axes(&axes, v);
                assert!(len(sub(a, b)) < 1e-4, "{c:?} {v:?}: {a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn fk_follows_later_parents_in_original_order() {
        for x in [10., 20.] {
            let root = (Q_IDENTITY, [x, 0., 0.]);
            let child = (Q_IDENTITY, [2., 0., 0.]);
            let ordered = fk(&[-1, 0], &[root, child]);
            let reversed = fk(&[1, -1], &[child, root]);
            assert_eq!(reversed[0].t, ordered[1].t);
            assert_eq!(reversed[1].t, ordered[0].t);
            assert_eq!(fk(&[1, 0], &[child, root])[0].t, [x + 2., 0., 0.]);
        }
    }

    #[test]
    fn fk_composes_standard_local_rotations() {
        // 90 deg around Z on root, -90 deg around Z on child: root * child == identity.
        let q90 = rotator_quat([0, 16384, 0]);
        let g = fk(
            &[-1, 0],
            &[(q90, [0.0, 0.0, 0.0]), (qconj(q90), [1.0, 0.0, 0.0])],
        );
        // Root rotated [1,0,0] -> [0,1,0], so child origin sits at [0,1,0].
        assert!((g[1].t[1] - 1.0).abs() < 1e-5, "{:?}", g[1].t);
        // Root (+90) * child (-90) == identity.
        assert!(qangle_deg(g[1].q, Q_IDENTITY) < 1e-3);
    }

    #[test]
    fn floor_z_ignores_single_outlier_in_large_cloud() {
        let mut pts = vec![[0.0, 0.0, -44.0]; 600];
        pts[0] = [0.0, 0.0, -999.0];
        assert!((floor_z(&pts) - (-44.0)).abs() < 1e-5);
    }

    #[test]
    fn rig_bind_skinning_is_identity_before_pawn_xf() {
        let mut mesh = IrSkeletalMesh::new("Test");
        mesh.skeleton.bones.push(IrBone {
            name: "Bip01".into(),
            parent: -1,
            bind_translation: [0.0, 0.0, 50.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        mesh.vertices.push(IrVertex {
            position: [1.0, 2.0, 3.0],
            normal: [0.0, 0.0, 1.0],
            uv: [0.0, 0.0],
            influences: vec![IrInfluence {
                bone: 0,
                weight: 1.0,
            }],
        });
        let rig = Rig::new(&mesh);
        let pts = rig.skin_pawn(&rig.bind_global, 1);
        assert!(len(sub(pts[0], [1.0, 2.0, 3.0])) < 1e-5);
    }
}
