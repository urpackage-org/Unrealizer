// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Lossless all-frame render-wedge welding and canonical bind-frame selection.

use std::collections::HashMap;

use crate::error::{ParseError, Result};
use crate::ir::IrSkeletalMesh;

/// Maximum per-frame Euclidean separation (UU) for two render wedges to weld
/// into the same physical vertex.
const WELD_EPS: f32 = 1e-4;
const WELD_EPS_SQ: f32 = WELD_EPS * WELD_EPS;
const BUCKET_SIZE: f32 = 5e-4;

/// Physical vertex mesh produced by welding render wedges with identical
/// all-frame trajectories, keeping the full bijection to render wedges, UVs,
/// and material slots.
#[derive(Debug, Clone)]
pub struct WeldedMesh {
    /// Per-frame physical vertex positions: `frames[frame_idx][vert_idx]`.
    pub frames: Vec<Vec<[f32; 3]>>,
    /// Bijection from render wedge (`IrSkeletalMesh::vertices`) to physical vertex.
    pub wedge_to_vert: Vec<usize>,
    /// Inverse map from physical vertex to its render wedges.
    pub vert_to_wedges: Vec<Vec<usize>>,
    /// Non-degenerate welded triangles `[v0, v1, v2]`.
    pub triangles: Vec<[usize; 3]>,
    /// Unique undirected edges `(u, v)` with `u < v`.
    pub edges: Vec<(usize, usize)>,
    /// Per-vertex adjacency list `(neighbor, frame_0_distance)`.
    pub adj: Vec<Vec<(usize, f32)>>,
    /// Render wedge UVs (`[u, v]`).
    pub wedge_uvs: Vec<[f32; 2]>,
    /// Render wedge `skin_index` resolved from sections + materials.
    pub wedge_skin_index: Vec<i32>,
}

impl WeldedMesh {
    /// Build a [`WeldedMesh`] from an [`IrSkeletalMesh`], welding wedges whose
    /// positions stay within `1e-4` UU across every frame.
    pub fn from_mesh(mesh: &IrSkeletalMesh) -> Result<Self> {
        let wedge_count = mesh.vertices.len();
        if wedge_count == 0 {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!("{}: mesh has no vertices to weld", mesh.name),
            });
        }

        let frame_count = 1 + mesh.morph_targets.len();
        let mut raw_frames: Vec<Vec<[f32; 3]>> = Vec::with_capacity(frame_count);
        let mut base_pos = Vec::with_capacity(wedge_count);
        for (wi, v) in mesh.vertices.iter().enumerate() {
            let p = v.position;
            if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
                return Err(ParseError::InvalidData {
                    offset: 0,
                    message: format!("{}: vertex {wi} has non-finite position {p:?}", mesh.name),
                });
            }
            base_pos.push(p);
        }
        raw_frames.push(base_pos);
        for (mi, mt) in mesh.morph_targets.iter().enumerate() {
            for (wi, d) in mt.position_deltas.iter().enumerate() {
                if !d[0].is_finite() || !d[1].is_finite() || !d[2].is_finite() {
                    return Err(ParseError::InvalidData {
                        offset: 0,
                        message: format!(
                            "{}: morph target {mi} ({}) vertex {wi} has non-finite delta {d:?}",
                            mesh.name, mt.name
                        ),
                    });
                }
            }
            let mut frame = raw_frames[0].clone();
            if mt.position_deltas.len() == wedge_count {
                for (wi, (p, d)) in frame.iter_mut().zip(&mt.position_deltas).enumerate() {
                    p[0] += d[0];
                    p[1] += d[1];
                    p[2] += d[2];
                    if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
                        return Err(ParseError::InvalidData {
                            offset: 0,
                            message: format!(
                                "{}: morph target {mi} ({}) vertex {wi} overflows to non-finite position",
                                mesh.name, mt.name
                            ),
                        });
                    }
                }
            }
            raw_frames.push(frame);
        }

        let mut wedge_to_vert = vec![0usize; wedge_count];
        let mut vert_to_wedges: Vec<Vec<usize>> = Vec::new();
        let mut grid: HashMap<(i64, i64, i64), Vec<usize>> =
            HashMap::with_capacity(wedge_count);

        for w in 0..wedge_count {
            let p0 = raw_frames[0][w];
            let key = bucket_key(p0);
            let mut matched: Option<usize> = None;

            if let Some(cell) = key {
                'search: for dx in -1..=1 {
                    for dy in -1..=1 {
                        for dz in -1..=1 {
                            let nkey = (cell.0 + dx, cell.1 + dy, cell.2 + dz);
                            let Some(cands) = grid.get(&nkey) else {
                                continue;
                            };
                            for &vi in cands {
                                let rep = vert_to_wedges[vi][0];
                                if trajectories_match(&raw_frames, w, rep) {
                                    matched = Some(vi);
                                    break 'search;
                                }
                            }
                        }
                    }
                }
            }

            if let Some(vi) = matched {
                wedge_to_vert[w] = vi;
                vert_to_wedges[vi].push(w);
            } else {
                let vi = vert_to_wedges.len();
                wedge_to_vert[w] = vi;
                vert_to_wedges.push(vec![w]);
                if let Some(cell) = key {
                    grid.entry(cell).or_default().push(vi);
                }
            }
        }

        let vert_count = vert_to_wedges.len();
        let mut frames = vec![vec![[0.0f32; 3]; vert_count]; frame_count];
        for f in 0..frame_count {
            for (vi, wedges) in vert_to_wedges.iter().enumerate() {
                if wedges.len() == 1 {
                    frames[f][vi] = raw_frames[f][wedges[0]];
                } else {
                    let mut sum = [0.0f64; 3];
                    for &w in wedges {
                        let p = raw_frames[f][w];
                        sum[0] += p[0] as f64;
                        sum[1] += p[1] as f64;
                        sum[2] += p[2] as f64;
                    }
                    let inv = 1.0 / wedges.len() as f64;
                    frames[f][vi] = [
                        (sum[0] * inv) as f32,
                        (sum[1] * inv) as f32,
                        (sum[2] * inv) as f32,
                    ];
                }
            }
        }

        let wedge_uvs = mesh.vertices.iter().map(|v| v.uv).collect();
        let mut wedge_skin_index = vec![0i32; wedge_count];
        for sec in &mesh.sections {
            let skin_idx = usize::try_from(sec.material_index)
                .ok()
                .and_then(|i| mesh.materials.get(i))
                .map_or(sec.material_index, |m| m.skin_index);
            let start = (sec.first_index as usize).min(mesh.indices.len());
            let end = start
                .saturating_add(sec.index_count as usize)
                .min(mesh.indices.len());
            for &idx in &mesh.indices[start..end] {
                if let Some(slot) = wedge_skin_index.get_mut(idx as usize) {
                    *slot = skin_idx;
                }
            }
        }

        let mut triangles = Vec::new();
        let mut edge_set: Vec<(usize, usize)> = Vec::new();
        for tri in mesh.indices.as_chunks::<3>().0 {
            let [a, b, c] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
            if a.max(b).max(c) >= wedge_count {
                continue;
            }
            let va = wedge_to_vert[a];
            let vb = wedge_to_vert[b];
            let vc = wedge_to_vert[c];
            if va != vb && vb != vc && vc != va {
                triangles.push([va, vb, vc]);
            }
            for (u, v) in [(va, vb), (vb, vc), (vc, va)] {
                if u != v {
                    edge_set.push(if u < v { (u, v) } else { (v, u) });
                }
            }
        }
        edge_set.sort_unstable();
        edge_set.dedup();

        let mut adj = vec![Vec::new(); vert_count];
        for &(u, v) in &edge_set {
            let d0 = dist3(frames[0][u], frames[0][v]);
            adj[u].push((v, d0));
            adj[v].push((u, d0));
        }

        Ok(Self {
            frames,
            wedge_to_vert,
            vert_to_wedges,
            triangles,
            edges: edge_set,
            adj,
            wedge_uvs,
            wedge_skin_index,
        })
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn vert_count(&self) -> usize {
        self.vert_to_wedges.len()
    }

    pub fn wedge_count(&self) -> usize {
        self.wedge_to_vert.len()
    }

    pub fn bounds_at(&self, frame: usize) -> ([f32; 3], [f32; 3]) {
        bounds(&self.frames[frame])
    }

    pub fn height_at(&self, frame: usize) -> f32 {
        let (lo, hi) = self.bounds_at(frame);
        (hi[2] - lo[2]).max(1e-4)
    }

    pub fn edge_lengths_at(&self, frame: usize) -> Vec<f32> {
        let pts = &self.frames[frame];
        self.edges
            .iter()
            .map(|&(u, v)| dist3(pts[u], pts[v]))
            .collect()
    }
}

/// Score every frame of `welded` and return the cleanest upright, symmetric,
/// limb-separated frame to use as a canonical bind pose (avoiding hunched
/// default frames like UT99 `StillSmFr[0]`).
pub fn pick_canonical_bind_frame(welded: &WeldedMesh) -> usize {
    ranked_canonical_frames(welded)
        .first()
        .map(|&(f, _)| f)
        .unwrap_or(0)
}

/// Return frames sorted best-first `(frame_idx, score)` for uprightness,
/// bilateral symmetry, torso stack alignment, and limb separation.
pub(crate) fn ranked_canonical_frames(welded: &WeldedMesh) -> Vec<(usize, f32)> {
    let f_count = welded.frame_count();
    let v_count = welded.vert_count();
    if f_count <= 1 || v_count == 0 {
        return vec![(0, 0.0)];
    }

    let heights: Vec<f32> = (0..f_count).map(|f| welded.height_at(f)).collect();
    let max_h = heights
        .iter()
        .copied()
        .filter(|h| h.is_finite())
        .fold(0.0f32, f32::max);
    if max_h <= 1e-4 {
        return vec![(0, 0.0)];
    }

    let stride = (v_count / 128).max(1);
    let mut scored = Vec::with_capacity(f_count);

    for f in 0..f_count {
        let pts = &welded.frames[f];
        let (lo, hi) = bounds(pts);
        let h = (hi[2] - lo[2]).max(1e-4);

        // Uprightness: severely crouched/dead/tucked frames get strong penalty.
        let height_pen = (1.0 - (h / max_h)).max(0.0)
            + if h < 0.80 * max_h {
                4.0 * (0.80 - h / max_h)
            } else {
                0.0
            };

        // Torso hunch: horizontal drift between lower half and upper half.
        let mut lo_xy = [0.0f32; 2];
        let mut hi_xy = [0.0f32; 2];
        let mut lo_n = 0usize;
        let mut hi_n = 0usize;
        let mut cx = 0.0f32;
        let mut cy = 0.0f32;
        for p in pts {
            cx += p[0];
            cy += p[1];
            let frac = (p[2] - lo[2]) / h;
            if frac <= 0.45 {
                lo_xy[0] += p[0];
                lo_xy[1] += p[1];
                lo_n += 1;
            } else if frac >= 0.55 {
                hi_xy[0] += p[0];
                hi_xy[1] += p[1];
                hi_n += 1;
            }
        }
        cx /= v_count as f32;
        cy /= v_count as f32;
        let hunch_pen = if lo_n > 0 && hi_n > 0 {
            let dx = hi_xy[0] / hi_n as f32 - lo_xy[0] / lo_n as f32;
            let dy = hi_xy[1] / hi_n as f32 - lo_xy[1] / lo_n as f32;
            dx.hypot(dy) / max_h
        } else {
            0.0
        };

        // 2D horizontal PCA eigenvectors for mirror symmetry & lateral vs fwd spread.
        let (mut cxx, mut cxy, mut cyy) = (0.0f64, 0.0f64, 0.0f64);
        for p in pts {
            let dx = (p[0] - cx) as f64;
            let dy = (p[1] - cy) as f64;
            cxx += dx * dx;
            cxy += dx * dy;
            cyy += dy * dy;
        }
        let theta = 0.5 * (2.0 * cxy).atan2(cxx - cyy);
        let axis0 = [theta.cos() as f32, theta.sin() as f32];
        let axis1 = [-axis0[1], axis0[0]];

        let mirror_err = |normal: [f32; 2]| -> f32 {
            let mut sum = 0.0f32;
            let mut cnt = 0usize;
            for p in pts.iter().step_by(stride) {
                let d = (p[0] - cx) * normal[0] + (p[1] - cy) * normal[1];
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
                sum += best_d2.sqrt();
                cnt += 1;
            }
            (sum / cnt.max(1) as f32) / max_h
        };

        let e0 = mirror_err(axis0);
        let e1 = mirror_err(axis1);
        let (sym_err, lat_axis, fwd_axis) = if e0 <= e1 {
            (e0, axis0, axis1)
        } else {
            (e1, axis1, axis0)
        };

        // Lateral arm separation (wider = cleaner A/T pose) vs lower-body stride.
        let mut lat_var = 0.0f32;
        let mut lo_fwd_var = 0.0f32;
        let mut lo_cnt = 0usize;
        for p in pts {
            let dx = p[0] - cx;
            let dy = p[1] - cy;
            let lat = dx * lat_axis[0] + dy * lat_axis[1];
            lat_var += lat * lat;
            if p[2] - lo[2] <= 0.45 * h {
                let fwd = dx * fwd_axis[0] + dy * fwd_axis[1];
                lo_fwd_var += fwd * fwd;
                lo_cnt += 1;
            }
        }
        let lat_spread = (lat_var / v_count as f32).sqrt() / max_h;
        let lo_fwd_spread = (lo_fwd_var / lo_cnt.max(1) as f32).sqrt() / max_h;

        let score = 3.0 * height_pen + 2.5 * hunch_pen + 4.5 * sym_err + 1.5 * lo_fwd_spread
            - 0.6 * lat_spread;
        scored.push((f, score));
    }

    scored.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    scored
}

fn bucket_key(p: [f32; 3]) -> Option<(i64, i64, i64)> {
    (p[0].is_finite() && p[1].is_finite() && p[2].is_finite()).then(|| {
        (
            (p[0] / BUCKET_SIZE).floor() as i64,
            (p[1] / BUCKET_SIZE).floor() as i64,
            (p[2] / BUCKET_SIZE).floor() as i64,
        )
    })
}

fn trajectories_match(raw_frames: &[Vec<[f32; 3]>], a: usize, b: usize) -> bool {
    for frame in raw_frames {
        let pa = frame[a];
        let pb = frame[b];
        let dx = pa[0] - pb[0];
        let dy = pa[1] - pb[1];
        let dz = pa[2] - pb[2];
        let d2 = dx * dx + dy * dy + dz * dz;
        if !d2.is_finite() || d2 > WELD_EPS_SQ {
            return false;
        }
    }
    true
}

pub(crate) fn bounds(points: &[[f32; 3]]) -> ([f32; 3], [f32; 3]) {
    if points.is_empty() {
        return ([0.0; 3], [0.0; 3]);
    }
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for p in points {
        for k in 0..3 {
            if p[k].is_finite() {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
    }
    if !lo[0].is_finite() {
        return ([0.0; 3], [0.0; 3]);
    }
    (lo, hi)
}

pub(crate) fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}
