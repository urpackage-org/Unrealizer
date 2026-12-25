// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Robust skin weight transfer between two meshes (in testing).
//!
//! Method from Abdrashitov, Raichstat, Monsen and Hill, "Robust Skin Weights
//! Transfer via Weight Inpainting", SIGGRAPH Asia 2023 Technical
//! Communications. Written from the paper; no code is copied.
//!
//! 1. **Match.** Each target vertex looks up the closest point on the source
//!    surface. It keeps that point's interpolated weights only when the point
//!    is close (a fraction of the target's bounding-box diagonal) and the two
//!    surface normals agree (within an angle).
//! 2. **Inpaint.** Every other vertex gets weights that minimise
//!    `tr(Wᵀ Q W)`, `Q = K + K M⁻¹ K`, with the matched vertices held fixed.
//!    `K` is the cotangent stiffness matrix and `M` the lumped mass matrix of
//!    the target mesh. This fills armpits, the area between the legs and
//!    clothing that does not touch the body with smooth weights instead of
//!    whatever bone happened to be nearest.
//!
//! Differences from the paper: the normal test allows 45 degrees instead of
//! 30, which suits low-poly game meshes better; cotangent weights are clamped to stay
//! positive, so slivers and obtuse triangles common in old game meshes cannot
//! make weights ring; a connected piece of the target with no matched vertex
//! keeps its closest-point weights (the system has no anchor there).

mod sparse;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::error::{ParseError, Result};
use crate::ir::{IrInfluence, IrSkeletalMesh};

use sparse::{conjugate_gradient, Csr};

/// Sparse per-vertex skin weights: `(bone index, weight)`.
pub type Weights = Vec<(usize, f32)>;

/// A triangle mesh by reference.
#[derive(Debug, Clone, Copy)]
pub struct SurfaceMesh<'a> {
    pub positions: &'a [[f32; 3]],
    pub triangles: &'a [[usize; 3]],
}

/// Settings for [`transfer_weights`].
#[derive(Debug, Clone)]
pub struct TransferOptions {
    /// A match is kept only when the closest source point lies within this
    /// fraction of the target's bounding-box diagonal (paper: 0.05).
    pub max_distance_ratio: f32,
    /// A match is kept only when the normals differ by at most this many
    /// degrees. The paper uses 30; 45 scored better on Epic's low-poly PS2
    /// UT99 characters (9 of 9 pairs closer to Epic's own weights).
    pub max_normal_angle_deg: f32,
    /// Also accept a match whose normal points the opposite way. Off by
    /// default: it lets an inner thigh take the other leg's weights.
    pub allow_flipped_normals: bool,
    /// Most bones per vertex in the result (4 for UE1-UE3).
    pub max_influences: usize,
}

impl Default for TransferOptions {
    fn default() -> Self {
        TransferOptions {
            max_distance_ratio: 0.05,
            max_normal_angle_deg: 45.0,
            allow_flipped_normals: false,
            max_influences: 4,
        }
    }
}

/// What a transfer did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TransferReport {
    /// Target vertices (welded by position).
    pub vertices: usize,
    /// Vertices that kept their closest-point weights.
    pub matched: usize,
    /// Vertices whose weights were inpainted.
    pub inpainted: usize,
    /// Vertices on a piece with no match, left with closest-point weights.
    pub unanchored: usize,
    /// Largest conjugate gradient iteration count over all bones.
    pub solver_iterations: usize,
    /// Largest final relative residual over all bones.
    pub solver_residual: f64,
}

/// Per-vertex closest-point lookup result.
#[derive(Debug, Clone)]
pub struct SurfaceMatch {
    /// Weights interpolated from the source at the closest point.
    pub weights: Weights,
    /// Distance to the closest source point.
    pub distance: f32,
    /// Cosine of the angle between target and source normals.
    pub normal_cos: f32,
}

/// Transfer `source_weights` (one entry per source vertex) onto `target`.
pub fn transfer_weights(
    source: SurfaceMesh<'_>,
    source_weights: &[Weights],
    target: SurfaceMesh<'_>,
    opts: &TransferOptions,
) -> Result<(Vec<Weights>, TransferReport)> {
    if source_weights.len() != source.positions.len() {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "source weights do not match the source vertex count".into(),
        });
    }
    let matches = closest_point_matches(source, source_weights, target)?;
    let diag = bbox_diagonal(target.positions).max(1e-6);
    let max_dist = opts.max_distance_ratio.max(0.0) * diag;
    let min_cos = opts
        .max_normal_angle_deg
        .clamp(0.0, 180.0)
        .to_radians()
        .cos();
    let known: Vec<Option<Weights>> = matches
        .iter()
        .map(|m| {
            let cos = if opts.allow_flipped_normals {
                m.normal_cos.abs()
            } else {
                m.normal_cos
            };
            (m.distance <= max_dist && cos >= min_cos).then(|| m.weights.clone())
        })
        .collect();
    let fallback: Vec<Weights> = matches.into_iter().map(|m| m.weights).collect();
    Ok(inpaint_weights(
        target,
        &known,
        &fallback,
        opts.max_influences,
    ))
}

/// Fill every `None` in `known` by weight inpainting over `target`.
/// `fallback[i]` is used where vertex `i` has no anchor to inpaint from (a
/// loose piece with no known vertex, or a vertex in no triangle).
pub fn inpaint_weights(
    target: SurfaceMesh<'_>,
    known: &[Option<Weights>],
    fallback: &[Weights],
    max_influences: usize,
) -> (Vec<Weights>, TransferReport) {
    let n = target.positions.len();
    let max_inf = max_influences.clamp(1, 8);
    let mut report = TransferReport {
        vertices: n,
        ..TransferReport::default()
    };
    let mut known: Vec<Option<Weights>> = known.to_vec();
    known.resize(n, None);

    // Anchor pieces that have no known vertex with their fallback weights.
    let tris: Vec<[usize; 3]> = target
        .triangles
        .iter()
        .copied()
        .filter(|t| t.iter().all(|&i| i < n) && t[0] != t[1] && t[1] != t[2] && t[0] != t[2])
        .collect();
    let comp = components(n, &tris);
    let mut comp_has_known: HashMap<usize, bool> = HashMap::new();
    for i in 0..n {
        let e = comp_has_known.entry(comp[i]).or_insert(false);
        *e |= known[i].is_some();
    }
    let mut in_tri = vec![false; n];
    for t in &tris {
        for &i in t {
            in_tri[i] = true;
        }
    }
    for i in 0..n {
        if known[i].is_none() && (!comp_has_known[&comp[i]] || !in_tri[i]) {
            known[i] = Some(fallback.get(i).cloned().unwrap_or_default());
            report.unanchored += 1;
        }
    }

    let unknown: Vec<usize> = (0..n).filter(|&i| known[i].is_none()).collect();
    report.matched = n - unknown.len() - report.unanchored;
    report.inpainted = unknown.len();

    let mut result: Vec<Weights> = known
        .iter()
        .map(|k| k.clone().unwrap_or_default())
        .collect();
    if unknown.is_empty() {
        for w in &mut result {
            *w = finish(w.clone(), max_inf);
        }
        return (result, report);
    }

    let (stiffness, mass) = cotangent_system(target.positions, &tris);
    let inv_mass: Vec<f64> = mass.iter().map(|m| 1.0 / m).collect();
    // Jacobi diagonal of Q restricted to the unknowns.
    let diag: Vec<f64> = unknown
        .iter()
        .map(|&i| {
            let mut d = 0.0;
            let mut kii = 0.0;
            for (j, v) in stiffness.row(i) {
                d += v * v * inv_mass[j];
                if j == i {
                    kii = v;
                }
            }
            kii + d
        })
        .collect();

    // Q z = K (z + M⁻¹ K z)
    let mut full = vec![0.0f64; n];
    let mut tmp = vec![0.0f64; n];
    let mut out = vec![0.0f64; n];
    let apply_q = |z: &[f64], out: &mut [f64], tmp: &mut [f64]| {
        stiffness.mul_into(z, tmp);
        let mut y = vec![0.0f64; n];
        for i in 0..n {
            y[i] = z[i] + tmp[i] * inv_mass[i];
        }
        stiffness.mul_into(&y, out);
    };

    let bones: BTreeSet<usize> = known
        .iter()
        .flatten()
        .flat_map(|w| w.iter().map(|&(b, _)| b))
        .collect();
    let mut solved: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); unknown.len()];
    let max_iterations = (unknown.len() * 20).clamp(200, 50_000);
    for &bone in &bones {
        full.iter_mut().for_each(|v| *v = 0.0);
        for i in 0..n {
            if let Some(w) = &known[i] {
                full[i] = w
                    .iter()
                    .filter(|&&(b, _)| b == bone)
                    .map(|&(_, v)| v as f64)
                    .sum();
            }
        }
        apply_q(&full, &mut out, &mut tmp);
        let rhs: Vec<f64> = unknown.iter().map(|&i| -out[i]).collect();
        let mut x = vec![0.0f64; unknown.len()];
        let mut scratch = vec![0.0f64; n];
        let mut scratch_out = vec![0.0f64; n];
        let mut scratch_tmp = vec![0.0f64; n];
        let outcome = conjugate_gradient(
            &mut |xu: &[f64], o: &mut [f64]| {
                scratch.iter_mut().for_each(|v| *v = 0.0);
                for (u, &i) in unknown.iter().enumerate() {
                    scratch[i] = xu[u];
                }
                apply_q(&scratch, &mut scratch_out, &mut scratch_tmp);
                for (u, &i) in unknown.iter().enumerate() {
                    o[u] = scratch_out[i];
                }
            },
            &diag,
            &rhs,
            &mut x,
            1e-9,
            max_iterations,
        );
        report.solver_iterations = report.solver_iterations.max(outcome.iterations);
        report.solver_residual = report.solver_residual.max(outcome.relative_residual);
        for (u, &v) in x.iter().enumerate() {
            if v > 1e-5 {
                solved[u].insert(bone, v);
            }
        }
    }

    for (u, &i) in unknown.iter().enumerate() {
        let w: Weights = solved[u].iter().map(|(&b, &v)| (b, v as f32)).collect();
        let w = finish(w, max_inf);
        result[i] = if w.is_empty() {
            finish(fallback.get(i).cloned().unwrap_or_default(), max_inf)
        } else {
            w
        };
    }
    for (i, w) in result.iter_mut().enumerate() {
        if slot_is_known(&known, i) {
            *w = finish(w.clone(), max_inf);
        }
    }
    (result, report)
}

fn slot_is_known(known: &[Option<Weights>], i: usize) -> bool {
    known.get(i).is_some_and(Option::is_some)
}

/// Clamp negatives, merge duplicates, keep the `k` largest, normalise.
fn finish(w: Weights, k: usize) -> Weights {
    let mut merged: BTreeMap<usize, f32> = BTreeMap::new();
    for (b, v) in w {
        if v.is_finite() && v > 0.0 {
            *merged.entry(b).or_insert(0.0) += v;
        }
    }
    let mut v: Weights = merged.into_iter().collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    v.truncate(k);
    let sum: f32 = v.iter().map(|x| x.1).sum();
    if sum <= 0.0 {
        return Vec::new();
    }
    v.iter_mut().for_each(|x| x.1 /= sum);
    v.retain(|x| x.1 > 1e-4);
    let sum: f32 = v.iter().map(|x| x.1).sum();
    v.iter_mut().for_each(|x| x.1 /= sum);
    v
}

/// Closest point on the source surface for every target vertex.
pub fn closest_point_matches(
    source: SurfaceMesh<'_>,
    source_weights: &[Weights],
    target: SurfaceMesh<'_>,
) -> Result<Vec<SurfaceMatch>> {
    let src_tris: Vec<[usize; 3]> = source
        .triangles
        .iter()
        .copied()
        .filter(|t| t.iter().all(|&i| i < source.positions.len()))
        .collect();
    if src_tris.is_empty() {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "source mesh has no triangles".into(),
        });
    }
    let src_normals = vertex_normals(source.positions, &src_tris);
    let tgt_normals = vertex_normals(target.positions, target.triangles);
    let grid = TriGrid::new(source.positions, &src_tris);
    let mut stamp = vec![u32::MAX; src_tris.len()];
    let mut out = Vec::with_capacity(target.positions.len());
    for (qi, &p) in target.positions.iter().enumerate() {
        let (ti, bary, d2) = grid.closest(
            p,
            tgt_normals[qi],
            source.positions,
            &src_normals,
            &src_tris,
            &mut stamp,
            qi as u32,
        );
        let t = src_tris[ti];
        let mut acc: BTreeMap<usize, f32> = BTreeMap::new();
        for k in 0..3 {
            if bary[k] <= 0.0 {
                continue;
            }
            for &(b, w) in &source_weights[t[k]] {
                *acc.entry(b).or_insert(0.0) += bary[k] * w;
            }
        }
        let mut n = [0.0f32; 3];
        for k in 0..3 {
            for (a, c) in n.iter_mut().zip(src_normals[t[k]]) {
                *a += bary[k] * c;
            }
        }
        let n = normalize(n);
        let normal_cos = dot(n, tgt_normals[qi]);
        out.push(SurfaceMatch {
            weights: acc.into_iter().collect(),
            distance: d2.max(0.0).sqrt(),
            normal_cos,
        });
    }
    Ok(out)
}

/// Transfer `source`'s skin weights onto `target` and give `target` the
/// source skeleton. Both meshes must already sit in the same space.
pub fn transfer_mesh_weights(
    source: &IrSkeletalMesh,
    target: &mut IrSkeletalMesh,
    opts: &TransferOptions,
) -> Result<TransferReport> {
    if source.skeleton.bones.is_empty() {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!(
                "{}: source mesh has no skeleton to copy weights from",
                source.name
            ),
        });
    }
    if !source
        .vertices
        .iter()
        .flat_map(|v| &v.influences)
        .any(|i| i.weight.is_finite() && i.weight > 0.0)
    {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("{}: source mesh has no weights", source.name),
        });
    }
    let src = Welded::from_mesh(source);
    let tgt = Welded::from_mesh(target);
    let src_weights: Vec<Weights> = src
        .first_wedge
        .iter()
        .map(|&w| {
            source.vertices[w]
                .influences
                .iter()
                .map(|i| (i.bone as usize, i.weight))
                .collect()
        })
        .collect();
    let (weights, report) = transfer_weights(
        SurfaceMesh {
            positions: &src.positions,
            triangles: &src.triangles,
        },
        &src_weights,
        SurfaceMesh {
            positions: &tgt.positions,
            triangles: &tgt.triangles,
        },
        opts,
    )?;
    let missing = weights.iter().filter(|w| w.is_empty()).count();
    if missing > 0 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!(
                "{}: no weights for {missing} of {} target points",
                target.name,
                weights.len()
            ),
        });
    }
    for (wedge, v) in target.vertices.iter_mut().enumerate() {
        v.influences = weights[tgt.wedge_to_point[wedge]]
            .iter()
            .map(|&(b, w)| IrInfluence {
                bone: b as u32,
                weight: w,
            })
            .collect();
    }
    target.skeleton = source.skeleton.clone();
    Ok(report)
}

/// Largest total weight difference (summed over bones, `0..=2`) at which two
/// coincident wedges still count as the same skinned point.
const SEAM_WEIGHT_TOLERANCE: f32 = 0.25;

fn same_skinning(a: &[IrInfluence], b: &[IrInfluence]) -> bool {
    let mut diff = BTreeMap::<u32, f32>::new();
    for i in a {
        *diff.entry(i.bone).or_default() += i.weight;
    }
    for i in b {
        *diff.entry(i.bone).or_default() -= i.weight;
    }
    diff.values().map(|d| d.abs()).sum::<f32>() <= SEAM_WEIGHT_TOLERANCE
}

/// Render wedges welded into points by position. Coincident wedges skinned
/// materially differently (touching but separate parts) stay separate points.
struct Welded {
    positions: Vec<[f32; 3]>,
    triangles: Vec<[usize; 3]>,
    wedge_to_point: Vec<usize>,
    first_wedge: Vec<usize>,
}

impl Welded {
    fn from_mesh(mesh: &IrSkeletalMesh) -> Self {
        let pts: Vec<[f32; 3]> = mesh.vertices.iter().map(|v| v.position).collect();
        let eps = (bbox_diagonal(&pts) * 1e-6).max(1e-6);
        let keys: Vec<[i64; 3]> = pts
            .iter()
            .map(|p| p.map(|c| (c / eps).round() as i64))
            .collect();
        let mut index: HashMap<[i64; 3], Vec<usize>> = HashMap::new();
        let mut positions = Vec::new();
        let mut first_wedge: Vec<usize> = Vec::new();
        let mut wedge_to_point = Vec::with_capacity(pts.len());
        for (w, (p, key)) in pts.iter().zip(&keys).enumerate() {
            let here = index.entry(*key).or_default();
            let found = here.iter().copied().find(|&id| {
                same_skinning(
                    &mesh.vertices[first_wedge[id]].influences,
                    &mesh.vertices[w].influences,
                )
            });
            let id = found.unwrap_or_else(|| {
                positions.push(*p);
                first_wedge.push(w);
                here.push(positions.len() - 1);
                positions.len() - 1
            });
            wedge_to_point.push(id);
        }
        let triangles = mesh
            .indices
            .as_chunks::<3>()
            .0
            .iter()
            .filter_map(|t| {
                let t = [t[0] as usize, t[1] as usize, t[2] as usize];
                if t.iter().any(|&i| i >= wedge_to_point.len()) {
                    return None;
                }
                // Degeneracy is about position: split seam points still coincide.
                let k = t.map(|i| keys[i]);
                let distinct = k[0] != k[1] && k[1] != k[2] && k[0] != k[2];
                distinct.then(|| t.map(|i| wedge_to_point[i]))
            })
            .collect();
        Welded {
            positions,
            triangles,
            wedge_to_point,
            first_wedge,
        }
    }
}

// ---- geometry helpers -------------------------------------------------------

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn normalize(a: [f32; 3]) -> [f32; 3] {
    let l = dot(a, a).sqrt();
    if l > 1e-20 {
        [a[0] / l, a[1] / l, a[2] / l]
    } else {
        [0.0, 0.0, 0.0]
    }
}

fn bbox(points: &[[f32; 3]]) -> ([f32; 3], [f32; 3]) {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for p in points {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    (lo, hi)
}

fn bbox_diagonal(points: &[[f32; 3]]) -> f32 {
    if points.is_empty() {
        return 0.0;
    }
    let (lo, hi) = bbox(points);
    dot(sub(hi, lo), sub(hi, lo)).sqrt()
}

/// Area-weighted vertex normals.
pub(crate) fn vertex_normals(positions: &[[f32; 3]], triangles: &[[usize; 3]]) -> Vec<[f32; 3]> {
    let mut n = vec![[0.0f32; 3]; positions.len()];
    for t in triangles {
        if t.iter().any(|&i| i >= positions.len()) {
            continue;
        }
        let f = cross(
            sub(positions[t[1]], positions[t[0]]),
            sub(positions[t[2]], positions[t[0]]),
        );
        for &i in t {
            for k in 0..3 {
                n[i][k] += f[k];
            }
        }
    }
    n.into_iter().map(normalize).collect()
}

/// Connected component id per vertex.
fn components(n: usize, triangles: &[[usize; 3]]) -> Vec<usize> {
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    for t in triangles {
        for k in 0..2 {
            let a = find(&mut parent, t[k]);
            let b = find(&mut parent, t[k + 1]);
            if a != b {
                parent[a] = b;
            }
        }
    }
    (0..n).map(|i| find(&mut parent, i)).collect()
}

/// Cotangent stiffness `K` (positive semidefinite) and lumped mass.
fn cotangent_system(positions: &[[f32; 3]], triangles: &[[usize; 3]]) -> (Csr, Vec<f64>) {
    let n = positions.len();
    let mut trip: Vec<(usize, usize, f64)> = Vec::with_capacity(triangles.len() * 12);
    let mut mass = vec![0.0f64; n];
    let p = |i: usize| positions[i].map(f64::from);
    let mut total_area = 0.0;
    let mut counted = 0usize;
    for t in triangles {
        let v = [p(t[0]), p(t[1]), p(t[2])];
        let e = |a: [f64; 3], b: [f64; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let d = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let c = |a: [f64; 3], b: [f64; 3]| {
            [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ]
        };
        let n2 = c(e(v[1], v[0]), e(v[2], v[0]));
        let area2 = d(n2, n2).sqrt();
        if area2 <= 1e-20 {
            continue;
        }
        total_area += area2 * 0.5;
        counted += 1;
        for &i in t {
            mass[i] += area2 / 6.0;
        }
        for k in 0..3 {
            // Angle at vertex k, opposite edge (i, j).
            let (i, j) = (t[(k + 1) % 3], t[(k + 2) % 3]);
            let a = e(v[(k + 1) % 3], v[k]);
            let b = e(v[(k + 2) % 3], v[k]);
            let cr = c(a, b);
            let cot = d(a, b) / d(cr, cr).sqrt().max(1e-20);
            let w = 0.5 * cot.clamp(1e-6, 1e4);
            trip.push((i, j, -w));
            trip.push((j, i, -w));
            trip.push((i, i, w));
            trip.push((j, j, w));
        }
    }
    let floor = if counted > 0 {
        (total_area / counted as f64) * 1e-6
    } else {
        1e-12
    };
    for m in &mut mass {
        *m = m.max(floor).max(1e-30);
    }
    (Csr::from_triplets(n, &trip), mass)
}

/// Uniform grid of triangles for closest-point queries.
struct TriGrid {
    lo: [f32; 3],
    cell: f32,
    dims: [usize; 3],
    cells: Vec<Vec<u32>>,
}

impl TriGrid {
    fn new(positions: &[[f32; 3]], tris: &[[usize; 3]]) -> Self {
        let used: Vec<[f32; 3]> = tris.iter().flat_map(|t| t.map(|i| positions[i])).collect();
        let (lo, hi) = bbox(&used);
        let ext = sub(hi, lo);
        let diag = dot(ext, ext).sqrt().max(1e-6);
        let cell = (diag / (tris.len() as f32).cbrt().max(1.0)).max(diag / 128.0);
        let dims = ext.map(|e| ((e / cell).floor() as usize + 1).clamp(1, 128));
        let mut cells = vec![Vec::new(); dims[0] * dims[1] * dims[2]];
        let to_cell = |x: f32, k: usize, lo: &[f32; 3]| -> usize {
            (((x - lo[k]) / cell).floor().max(0.0) as usize).min(dims[k] - 1)
        };
        for (ti, t) in tris.iter().enumerate() {
            let (tlo, thi) = bbox(&t.map(|i| positions[i]));
            let a = [0, 1, 2].map(|k| to_cell(tlo[k], k, &lo));
            let b = [0, 1, 2].map(|k| to_cell(thi[k], k, &lo));
            for x in a[0]..=b[0] {
                for y in a[1]..=b[1] {
                    for z in a[2]..=b[2] {
                        cells[(z * dims[1] + y) * dims[0] + x].push(ti as u32);
                    }
                }
            }
        }
        TriGrid {
            lo,
            cell,
            dims,
            cells,
        }
    }

    /// `(triangle, barycentric, squared distance)` of the closest point,
    /// breaking equal-distance ties by best normal agreement.
    #[allow(clippy::too_many_arguments)]
    fn closest(
        &self,
        p: [f32; 3],
        target_normal: [f32; 3],
        positions: &[[f32; 3]],
        src_normals: &[[f32; 3]],
        tris: &[[usize; 3]],
        stamp: &mut [u32],
        query: u32,
    ) -> (usize, [f32; 3], f32) {
        let c = [0, 1, 2].map(|k| {
            (((p[k] - self.lo[k]) / self.cell).floor().max(0.0) as usize).min(self.dims[k] - 1)
        });
        let mut best = (0usize, [1.0f32, 0.0, 0.0], f32::INFINITY, f32::NEG_INFINITY);
        let tie_eps = (self.cell * 1e-4).powi(2).max(1e-10);
        let max_r = self.dims.iter().copied().max().unwrap_or(1);
        for r in 0..=max_r {
            let lo = c.map(|v| v as isize - r as isize);
            let hi = c.map(|v| v as isize + r as isize);
            for z in lo[2].max(0)..=hi[2].min(self.dims[2] as isize - 1) {
                for y in lo[1].max(0)..=hi[1].min(self.dims[1] as isize - 1) {
                    for x in lo[0].max(0)..=hi[0].min(self.dims[0] as isize - 1) {
                        let on_shell = x == lo[0]
                            || x == hi[0]
                            || y == lo[1]
                            || y == hi[1]
                            || z == lo[2]
                            || z == hi[2];
                        if !on_shell {
                            continue;
                        }
                        let idx =
                            (z as usize * self.dims[1] + y as usize) * self.dims[0] + x as usize;
                        for &ti in &self.cells[idx] {
                            let ti = ti as usize;
                            if stamp[ti] == query {
                                continue;
                            }
                            stamp[ti] = query;
                            let t = tris[ti];
                            let (bary, d2) =
                                crate::convert::vertex_to_skeletal::procrustes::closest_pt_3d_tri(
                                    p,
                                    positions[t[0]],
                                    positions[t[1]],
                                    positions[t[2]],
                                );
                            if d2 <= best.2 + tie_eps {
                                let mut n = [0.0f32; 3];
                                for k in 0..3 {
                                    for (a, c) in n.iter_mut().zip(src_normals[t[k]]) {
                                        *a += bary[k] * c;
                                    }
                                }
                                let ncos = dot(normalize(n), target_normal);
                                let strictly_closer = d2 + tie_eps < best.2;
                                let tied_better_normal =
                                    (d2 - best.2).abs() <= tie_eps && ncos > best.3;
                                if strictly_closer || tied_better_normal {
                                    best = (ti, bary, d2, ncos);
                                }
                            }
                        }
                    }
                }
            }
            let reach = r as f32 * self.cell;
            if best.2.is_finite() && best.2 <= reach * reach {
                break;
            }
        }
        (best.0, best.1, best.2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A flat grid in the XY plane, `n` x `n` quads over `[0, size]`.
    fn plane(n: usize, size: f32, z: f32) -> (Vec<[f32; 3]>, Vec<[usize; 3]>) {
        let mut p = Vec::new();
        for j in 0..=n {
            for i in 0..=n {
                p.push([i as f32 * size / n as f32, j as f32 * size / n as f32, z]);
            }
        }
        let mut t = Vec::new();
        let id = |i: usize, j: usize| j * (n + 1) + i;
        for j in 0..n {
            for i in 0..n {
                t.push([id(i, j), id(i + 1, j), id(i + 1, j + 1)]);
                t.push([id(i, j), id(i + 1, j + 1), id(i, j + 1)]);
            }
        }
        (p, t)
    }

    fn two_bone_weights(p: &[[f32; 3]], size: f32) -> Vec<Weights> {
        p.iter()
            .map(|q| {
                let a = (q[0] / size).clamp(0.0, 1.0);
                vec![(0, 1.0 - a), (1, a)]
            })
            .collect()
    }

    #[test]
    fn identical_mesh_keeps_weights() {
        let (p, t) = plane(8, 10.0, 0.0);
        let w = two_bone_weights(&p, 10.0);
        let mesh = SurfaceMesh {
            positions: &p,
            triangles: &t,
        };
        let (out, report) = transfer_weights(mesh, &w, mesh, &TransferOptions::default()).unwrap();
        assert_eq!(report.matched, p.len());
        assert_eq!(report.inpainted, 0);
        for (a, b) in out.iter().zip(&w) {
            let get = |w: &Weights, bone| w.iter().find(|x| x.0 == bone).map_or(0.0, |x| x.1);
            assert!((get(a, 1) - get(b, 1)).abs() < 1e-4);
        }
    }

    #[test]
    fn far_vertices_are_inpainted_smoothly() {
        // Source: two strips at x in [0,3] and [7,10]; target: full plane.
        // The middle has no close source, so it must be inpainted and blend
        // between the bone-0 side and the bone-1 side.
        let (sp, st) = plane(10, 10.0, 0.0);
        let keep: Vec<[usize; 3]> = st
            .iter()
            .copied()
            .filter(|t| {
                let cx = t.iter().map(|&i| sp[i][0]).sum::<f32>() / 3.0;
                !(3.0..=7.0).contains(&cx)
            })
            .collect();
        let sw: Vec<Weights> = sp
            .iter()
            .map(|q| {
                if q[0] < 5.0 {
                    vec![(0, 1.0)]
                } else {
                    vec![(1, 1.0)]
                }
            })
            .collect();
        let (tp, tt) = plane(20, 10.0, 0.0);
        let opts = TransferOptions {
            max_distance_ratio: 0.02,
            ..TransferOptions::default()
        };
        let (out, report) = transfer_weights(
            SurfaceMesh {
                positions: &sp,
                triangles: &keep,
            },
            &sw,
            SurfaceMesh {
                positions: &tp,
                triangles: &tt,
            },
            &opts,
        )
        .unwrap();
        assert!(report.inpainted > 0, "{report:?}");
        assert!(report.solver_residual < 1e-6, "{report:?}");
        let w1 = |i: usize| out[i].iter().find(|x| x.0 == 1).map_or(0.0, |x| x.1);
        // Middle row: weight of bone 1 rises monotonically from left to right.
        let row = 10;
        let mut last = -1.0f32;
        for i in 0..=20 {
            let v = w1(row * 21 + i);
            assert!(v >= last - 1e-3, "not monotonic at {i}: {v} < {last}");
            last = v;
        }
        let mid = w1(row * 21 + 10);
        assert!((mid - 0.5).abs() < 0.1, "middle weight {mid}");
        for w in &out {
            let s: f32 = w.iter().map(|x| x.1).sum();
            assert!((s - 1.0).abs() < 1e-4);
        }
    }

    #[test]
    fn opposite_normal_is_rejected() {
        // Target plane faces -Z (flipped winding) right on top of the source.
        let (p, t) = plane(4, 10.0, 0.0);
        let flipped: Vec<[usize; 3]> = t.iter().map(|t| [t[0], t[2], t[1]]).collect();
        let w = two_bone_weights(&p, 10.0);
        let src = SurfaceMesh {
            positions: &p,
            triangles: &t,
        };
        let tgt = SurfaceMesh {
            positions: &p,
            triangles: &flipped,
        };
        let (_, strict) = transfer_weights(src, &w, tgt, &TransferOptions::default()).unwrap();
        assert_eq!(strict.matched, 0);
        assert_eq!(strict.unanchored, p.len());
        let loose = TransferOptions {
            allow_flipped_normals: true,
            ..TransferOptions::default()
        };
        let (_, ok) = transfer_weights(src, &w, tgt, &loose).unwrap();
        assert_eq!(ok.matched, p.len());
    }

    #[test]
    fn welding_keeps_differently_skinned_touching_vertices_apart() {
        let wedge = |bone| {
            let mut v = crate::ir::IrVertex::new([1.0, 2.0, 3.0], [0.0; 2]);
            v.influences = vec![IrInfluence { bone, weight: 1.0 }];
            v
        };
        let mut mesh = IrSkeletalMesh::new("touching");
        mesh.vertices = vec![wedge(0), wedge(0), wedge(1)];
        let welded = Welded::from_mesh(&mesh);
        assert_eq!(welded.wedge_to_point, [0, 0, 1]);
        assert_eq!(welded.first_wedge, [0, 2]);
    }

    #[test]
    fn empty_solve_caps_and_normalises_fallback_weights() {
        let target = SurfaceMesh {
            positions: &[[0.0; 3], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]],
            triangles: &[[0, 1, 2]],
        };
        let known = [Some(vec![(0, 1.0)]), None, None];
        let fallback = vec![vec![(0, 0.6), (1, 0.4)]; 3];
        let (weights, _) = inpaint_weights(target, &known, &fallback, 1);
        assert_eq!(weights, vec![vec![(0, 1.0)]; 3]);
    }

    #[test]
    fn transfer_rejects_missing_weights_before_changing_target() {
        let mut source = IrSkeletalMesh::new("source");
        source.skeleton.add_bone(crate::ir::IrBone::new("root", -1));
        for p in [[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            source.vertices.push(crate::ir::IrVertex::new(p, [0.0; 2]));
        }
        source.indices = vec![0, 1, 2];
        let mut target = source.clone();
        target.skeleton.bones.clear();
        let opts = TransferOptions::default();
        let err = transfer_mesh_weights(&source, &mut target, &opts).unwrap_err();
        assert!(err.to_string().contains("source mesh has no weights"));
        source.vertices[0].influences.push(IrInfluence {
            bone: 0,
            weight: 1.0,
        });
        let err = transfer_mesh_weights(&source, &mut target, &opts).unwrap_err();
        assert!(err.to_string().contains("2 of 3 target points"));
        assert!(target.skeleton.bones.is_empty());
        assert!(target.vertices[0].influences.is_empty());
    }

    #[test]
    fn finish_caps_and_normalises() {
        let w = finish(
            vec![
                (0, 0.5),
                (1, 0.3),
                (2, 0.1),
                (3, 0.05),
                (4, 0.05),
                (1, -0.2),
            ],
            4,
        );
        assert_eq!(w.len(), 4);
        let s: f32 = w.iter().map(|x| x.1).sum();
        assert!((s - 1.0).abs() < 1e-6);
        assert_eq!(w[0].0, 0);
    }
}

/// Benchmark on Epic's official PS2 UT99 characters, which share one rig:
/// copy one character's weights onto another and score the result against
/// the receiving character's own artist weights. Compares plain nearest-point
/// transfer with robust transfer. Run with
/// `UNREALIZER_UT99_PS2_DIR=<folder of PS2 .PSK files> cargo test --release
/// -p unrealizer-core bench_ps2_weight_transfer -- --ignored --nocapture`.
#[cfg(test)]
mod bench {
    use super::*;

    fn load(dir: &std::path::Path, name: &str) -> Option<IrSkeletalMesh> {
        let bytes = std::fs::read(dir.join(name)).ok()?;
        crate::assets::psk::read_psk(name, &bytes).ok()
    }

    /// Mean per-point L1 weight error and share of points whose main bone
    /// differs, with bones matched by name.
    fn score(result: &IrSkeletalMesh, truth: &IrSkeletalMesh) -> (f32, f32) {
        let name_of =
            |m: &IrSkeletalMesh, b: u32| m.skeleton.bones[b as usize].name.to_ascii_lowercase();
        let mut l1 = 0.0f32;
        let mut wrong = 0usize;
        let n = truth.vertices.len().min(result.vertices.len());
        for i in 0..n {
            let mut map: BTreeMap<String, (f32, f32)> = BTreeMap::new();
            for inf in &result.vertices[i].influences {
                map.entry(name_of(result, inf.bone)).or_default().0 += inf.weight;
            }
            for inf in &truth.vertices[i].influences {
                map.entry(name_of(truth, inf.bone)).or_default().1 += inf.weight;
            }
            l1 += map.values().map(|(a, b)| (a - b).abs()).sum::<f32>();
            let top = |pick: fn(&(f32, f32)) -> f32| {
                map.iter()
                    .max_by(|a, b| pick(a.1).total_cmp(&pick(b.1)))
                    .map(|(k, _)| k.clone())
            };
            if top(|v| v.0) != top(|v| v.1) {
                wrong += 1;
            }
        }
        (l1 / n.max(1) as f32, 100.0 * wrong as f32 / n.max(1) as f32)
    }

    #[test]
    #[ignore]
    fn bench_ps2_weight_transfer() {
        let Some(dir) = std::env::var_os("UNREALIZER_UT99_PS2_DIR").map(std::path::PathBuf::from)
        else {
            eprintln!("set UNREALIZER_UT99_PS2_DIR");
            return;
        };
        let pairs = [
            ("ut_ps2_male.PSK", "ut_ps2_male_commando.PSK"),
            ("ut_ps2_male.PSK", "ut_ps2_male_soldier_rawsteel.PSK"),
            ("ut_ps2_male.PSK", "ut_ps2_male_comm_goth.PSK"),
            ("ut_ps2_male.PSK", "ut_ps2_male_commheavy.PSK"),
            ("ut_ps2_male.PSK", "ut_ps2_male_skaarj.PSK"),
            ("ut_ps2_male_commando.PSK", "ut_ps2_male.PSK"),
            ("ut_ps2_fem_soldier.PSK", "ut_ps2_fem_commando.PSK"),
            ("ut_ps2_fem_commando.PSK", "ut_ps2_fem_soldier.PSK"),
            ("ut_ps2_fem.PSK", "ut_ps2_fem_soldstrong.PSK"),
        ];
        let nearest = TransferOptions {
            max_distance_ratio: f32::INFINITY,
            max_normal_angle_deg: 180.0,
            allow_flipped_normals: true,
            max_influences: 4,
        };
        println!(
            "\n{:<34} {:<34} {:>9} {:>9} {:>8} {:>8} {:>7}",
            "Source", "Target", "L1 near", "L1 rob", "%wrong n", "%wrong r", "%fill"
        );
        for (src_name, tgt_name) in pairs {
            let (Some(src), Some(truth)) = (load(&dir, src_name), load(&dir, tgt_name)) else {
                println!("{src_name} -> {tgt_name}: missing");
                continue;
            };
            let mut a = truth.clone();
            transfer_mesh_weights(&src, &mut a, &nearest).expect("nearest");
            let mut b = truth.clone();
            let env = |k: &str, d: f32| {
                std::env::var(k)
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(d)
            };
            let robust = TransferOptions {
                max_distance_ratio: env("UNREALIZER_WT_DIST", 0.05),
                max_normal_angle_deg: env("UNREALIZER_WT_ANGLE", 45.0),
                ..TransferOptions::default()
            };
            let report = transfer_mesh_weights(&src, &mut b, &robust).expect("robust");
            let (l1a, wa) = score(&a, &truth);
            let (l1b, wb) = score(&b, &truth);
            println!(
                "{:<34} {:<34} {:>9.4} {:>9.4} {:>7.2}% {:>7.2}% {:>6.1}%  {report:?}",
                src_name,
                tgt_name,
                l1a,
                l1b,
                wa,
                wb,
                100.0 * report.inpainted as f32 / report.vertices.max(1) as f32,
            );
        }
    }
}
