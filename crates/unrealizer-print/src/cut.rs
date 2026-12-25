// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Split a model into printable parts: by separate pieces, by plane cuts
//! (with the cut faces capped so every part stays solid), or automatically
//! so each part fits a printer's build volume.

use std::collections::HashMap;

use glam::Vec3;

use crate::earcut::earcut;
use crate::model::Mesh;
use crate::repair;

/// Cut `mesh` by the plane `p[axis] = at`. Returns (below, above). Closed
/// input gives closed parts: cut faces are capped with `cap_material`.
/// The bool is false when some cut outline was open and left uncapped.
pub fn cut(mesh: &Mesh, axis: usize, at: f32, cap_material: u32) -> (Mesh, Mesh, bool) {
    const EPS: f32 = 1e-4;
    let mut positions = mesh.positions.clone();
    let side: Vec<f32> = positions
        .iter()
        .map(|p| {
            let d = p[axis] - at;
            if d.abs() < EPS {
                0.0
            } else {
                d
            }
        })
        .collect();
    let uvs = mesh.has_uvs();
    let colors = mesh.has_colors();
    let mut halves = [Mesh::default(), Mesh::default()];
    let mut cache: HashMap<(u32, u32), u32> = HashMap::new();
    let mut split_vertex = |a: u32, b: u32, positions: &mut Vec<Vec3>| -> (u32, f32) {
        if side[a as usize] == 0.0 {
            return (a, 0.0);
        }
        if side[b as usize] == 0.0 {
            return (b, 1.0);
        }
        let f = side[a as usize] / (side[a as usize] - side[b as usize]);
        let key = if a < b { (a, b) } else { (b, a) };
        let id = *cache.entry(key).or_insert_with(|| {
            let mut p = positions[a as usize].lerp(positions[b as usize], f);
            p[axis] = at;
            positions.push(p);
            (positions.len() - 1) as u32
        });
        (id, f)
    };
    let lerp_uv =
        |a: [f32; 2], b: [f32; 2], f: f32| [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f];

    for (t, tri) in mesh.triangles.iter().enumerate() {
        let above = tri.map(|i| side[i as usize] >= 0.0);
        let mat = mesh.material.get(t).copied().unwrap_or(0);
        let uv = if uvs { mesh.uvs[t] } else { [[0.0; 2]; 3] };
        let col = if colors { mesh.colors[t] } else { [0; 4] };
        let mut push = |h: usize, tri: [u32; 3], tuv: [[f32; 2]; 3]| {
            if tri[0] == tri[1] || tri[0] == tri[2] || tri[1] == tri[2] {
                return;
            }
            halves[h].triangles.push(tri);
            halves[h].material.push(mat);
            if uvs {
                halves[h].uvs.push(tuv);
            }
            if colors {
                halves[h].colors.push(col);
            }
        };
        if above[0] == above[1] && above[1] == above[2] {
            push(above[0] as usize, *tri, uv);
            continue;
        }
        // The lone vertex is the one on its own side.
        let k = if above[0] != above[1] && above[0] != above[2] {
            0
        } else if above[1] != above[0] && above[1] != above[2] {
            1
        } else {
            2
        };
        let (l, o1, o2) = (tri[k], tri[(k + 1) % 3], tri[(k + 2) % 3]);
        let (ul, u1, u2) = (uv[k], uv[(k + 1) % 3], uv[(k + 2) % 3]);
        let (i1, f1) = split_vertex(l, o1, &mut positions);
        let (i2, f2) = split_vertex(l, o2, &mut positions);
        let (uv1, uv2) = (lerp_uv(ul, u1, f1), lerp_uv(ul, u2, f2));
        let lone_side = above[k] as usize;
        push(lone_side, [l, i1, i2], [ul, uv1, uv2]);
        push(1 - lone_side, [i1, o1, o2], [uv1, u1, u2]);
        push(1 - lone_side, [i1, o2, i2], [uv1, u2, uv2]);
    }

    let mut all_capped = true;
    let mut out = Vec::new();
    for (h, mut half) in halves.into_iter().enumerate() {
        half.positions = positions.clone();
        // Below gets a cap facing +axis, above one facing -axis.
        all_capped &= cap(&mut half, axis, at, h == 0, cap_material);
        out.push(half.retain(|_| true));
    }
    let above = out.pop().unwrap_or_default();
    let below = out.pop().unwrap_or_default();
    (below, above, all_capped)
}

/// Close the boundary loops lying on the cut plane with flat caps.
fn cap(mesh: &mut Mesh, axis: usize, at: f32, facing_positive: bool, material: u32) -> bool {
    let on_plane = |p: Vec3| (p[axis] - at).abs() < 1e-3;
    // Directed boundary edges.
    let mut count: HashMap<(u32, u32), u32> = HashMap::new();
    for t in &mesh.triangles {
        for k in 0..3 {
            *count.entry((t[k], t[(k + 1) % 3])).or_default() += 1;
        }
    }
    let mut next: HashMap<u32, Vec<u32>> = HashMap::new();
    for &(a, b) in count.keys() {
        if count.contains_key(&(b, a)) {
            continue;
        }
        if on_plane(mesh.positions[a as usize]) && on_plane(mesh.positions[b as usize]) {
            next.entry(a).or_default().push(b);
        }
    }
    if next.is_empty() {
        return true;
    }
    let (u, w) = ((axis + 1) % 3, (axis + 2) % 3);
    let (mut loops, mut closed_all) = repair::closed_loops(next);
    for lp in &mut loops {
        // Caps walk the outline backwards.
        lp.reverse();
    }
    let p2 = |m: &Mesh, i: u32| {
        let p = m.positions[i as usize];
        (p[u] as f64, p[w] as f64)
    };
    let area = |m: &Mesh, lp: &[u32]| -> f64 {
        let mut a = 0.0;
        for i in 0..lp.len() {
            let (x0, y0) = p2(m, lp[i]);
            let (x1, y1) = p2(m, lp[(i + 1) % lp.len()]);
            a += x0 * y1 - x1 * y0;
        }
        a * 0.5
    };
    // With the cap winding, outer outlines turn the cap's way; holes the other.
    let sign = if facing_positive { 1.0 } else { -1.0 };
    let (mut outers, holes): (Vec<Vec<u32>>, Vec<Vec<u32>>) = loops
        .into_iter()
        .partition(|lp| area(mesh, lp) * sign > 0.0);
    outers.sort_by(|a, b| {
        area(mesh, a)
            .abs()
            .partial_cmp(&area(mesh, b).abs())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut assigned: Vec<Vec<Vec<u32>>> = vec![Vec::new(); outers.len()];
    for h in holes {
        // Smallest outer outline containing the hole. Corners they share say
        // nothing about that.
        if let Some(o) = outers.iter().position(|o| {
            let outline: Vec<_> = o.iter().map(|&i| p2(mesh, i)).collect();
            h.iter()
                .find(|v| !o.contains(v))
                .is_some_and(|&v| point_in_polygon(p2(mesh, v), &outline))
        }) {
            assigned[o].push(h);
        } else {
            closed_all = false;
        }
    }
    let uvs = mesh.has_uvs();
    let colors = mesh.has_colors();
    for (outer, holes) in outers.iter().zip(&assigned) {
        let mut ids: Vec<u32> = outer.clone();
        let mut hole_starts = Vec::new();
        for h in holes {
            hole_starts.push(ids.len());
            ids.extend_from_slice(h);
        }
        let mut coords = Vec::with_capacity(ids.len() * 2);
        for &i in &ids {
            let (x, y) = p2(mesh, i);
            coords.push(x);
            coords.push(y);
        }
        for t in earcut(&coords, &hole_starts) {
            let (a, b, c) = (
                (coords[t[0] * 2], coords[t[0] * 2 + 1]),
                (coords[t[1] * 2], coords[t[1] * 2 + 1]),
                (coords[t[2] * 2], coords[t[2] * 2 + 1]),
            );
            let ccw = (b.0 - a.0) * (c.1 - a.1) - (c.0 - a.0) * (b.1 - a.1) > 0.0;
            let tri = if ccw == facing_positive {
                [ids[t[0]], ids[t[1]], ids[t[2]]]
            } else {
                [ids[t[0]], ids[t[2]], ids[t[1]]]
            };
            mesh.triangles.push(tri);
            mesh.material.push(material);
            if uvs {
                mesh.uvs.push([[0.0; 2]; 3]);
            }
            if colors {
                mesh.colors.push([160, 160, 160, 255]);
            }
        }
    }
    closed_all
}

fn point_in_polygon(p: (f64, f64), poly: &[(f64, f64)]) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        if (yi > p.1) != (yj > p.1) && p.0 < (xj - xi) * (p.1 - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// One mesh per connected piece, largest first.
pub fn split_pieces(mesh: &Mesh) -> Vec<Mesh> {
    let (piece, count) = repair::pieces(mesh);
    let mut parts: Vec<Mesh> = (0..count as u32)
        .map(|p| mesh.retain(|t| piece[t] == p))
        .collect();
    parts.sort_by(|a, b| {
        b.signed_volume()
            .abs()
            .partial_cmp(&a.signed_volume().abs())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    parts
}

/// Cut until every part fits inside `bed` (x, y, z in mm). Each oversize
/// axis is cut into equal slabs. Returns the parts and whether every cut
/// could be capped.
pub fn split_to_fit(mesh: &Mesh, bed: Vec3, cap_material: u32) -> (Vec<Mesh>, bool) {
    const MAX_SPLIT_PARTS: usize = 64;
    let mut parts = vec![mesh.clone()];
    let mut capped = true;
    for axis in [2usize, 0, 1] {
        let total = parts.len();
        let mut next = Vec::new();
        for (idx, part) in parts.into_iter().enumerate() {
            let Some((lo, hi)) = part.bounds() else {
                continue;
            };
            let size = hi[axis] - lo[axis];
            let limit = bed[axis] * 0.95;
            if !limit.is_finite() || limit <= 0.0 || !size.is_finite() || size <= limit {
                next.push(part);
                continue;
            }
            let reserved_for_rest = total - idx - 1;
            let budget = MAX_SPLIT_PARTS
                .saturating_sub(next.len().saturating_add(reserved_for_rest))
                .max(1);
            let n = ((size / limit).ceil() as usize).clamp(1, budget);
            if n <= 1 {
                next.push(part);
                continue;
            }
            let mut rest = part;
            for k in 1..n {
                let at = lo[axis] + size * k as f32 / n as f32;
                let (below, above, ok) = cut(&rest, axis, at, cap_material);
                capped &= ok;
                if !below.triangles.is_empty() {
                    next.push(below);
                }
                rest = above;
            }
            if !rest.triangles.is_empty() {
                next.push(rest);
            }
        }
        parts = next;
    }
    (parts, capped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repair::{analyze, tests::split_cube, weld};

    fn cube(size: f32) -> Mesh {
        let mut m = split_cube(false);
        weld(&mut m, 1e-4);
        m.transform(|p| p * size);
        m
    }

    #[test]
    fn cut_on_existing_ring_reuses_vertices() {
        let mut prism = cube(5.0);
        let mut upper = prism.clone();
        upper.transform(|p| p + Vec3::Z * 5.0);
        prism.append(&upper, 0);
        prism = prism.retain(|t| !(0..3).all(|k| prism.corner(t, k).z == 5.0));
        weld(&mut prism, 1e-4);
        let (low, high, capped) = cut(&prism, 2, 5.0, 0);
        assert!(capped);
        for part in [&low, &high] {
            assert!(analyze(part).watertight);
            assert!((0..part.triangles.len()).all(|t| part.area(t) > 0.0));
        }
        assert!((low.signed_volume() + high.signed_volume() - prism.signed_volume()).abs() < 1e-4);
    }

    #[test]
    fn an_outline_that_touches_itself_is_always_capped_the_same_way() {
        // Two boxes sharing one upright edge.
        let mut m = cube(10.0);
        let mut other = m.clone();
        other.transform(|p| p + Vec3::new(10.0, 10.0, 0.0));
        m.append(&other, 0);
        weld(&mut m, 1e-4);
        let (first, _, _) = cut(&m, 2, 4.0, 0);
        assert!((0..first.triangles.len()).all(|t| first.area(t) > 0.0));
        for _ in 0..32 {
            assert_eq!(cut(&m, 2, 4.0, 0).0.triangles, first.triangles);
        }
    }

    #[test]
    fn a_cavity_that_touches_the_outline_stays_open() {
        // Upright walls around an outline, from z 0 to 10.
        let walls = |outline: &[(f32, f32)]| {
            let mut m = Mesh::default();
            for (i, &(x, y)) in outline.iter().enumerate() {
                let (x2, y2) = outline[(i + 1) % outline.len()];
                let at = m.positions.len() as u32;
                m.positions.extend(
                    [(x, y, 0.0), (x2, y2, 0.0), (x2, y2, 10.0), (x, y, 10.0)].map(Vec3::from),
                );
                m.triangles
                    .extend([[at, at + 1, at + 2], [at, at + 2, at + 3]]);
                m.material.extend([0, 0]);
            }
            m
        };
        let square = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
        // It touches the square in one corner, wherever its walls start.
        let mut kite = [(8.0, 6.0), (6.0, 6.0), (6.0, 8.0), (10.0, 10.0)];
        for turn in 0..8 {
            kite.rotate_left(1);
            let (mut m, other) = if turn < 4 {
                (walls(&square), walls(&kite))
            } else {
                (walls(&kite), walls(&square))
            };
            m.append(&other, 0);
            weld(&mut m, 1e-4);
            let (below, above, capped) = cut(&m, 2, 5.0, 0);
            assert!(capped);
            for part in [below, above] {
                let flat = |t: &usize| (0..3).all(|k| part.corner(*t, k).z == 5.0);
                let cap: f32 = (0..part.triangles.len())
                    .filter(flat)
                    .map(|t| part.area(t))
                    .sum();
                assert!((cap - 92.0).abs() < 1e-3, "{cap}");
            }
        }
    }

    #[test]
    fn cut_cube_gives_two_closed_halves() {
        let m = cube(10.0);
        let (below, above, ok) = cut(&m, 2, 4.0, 0);
        assert!(ok);
        let (sb, sa) = (analyze(&below), analyze(&above));
        assert!(sb.watertight && sa.watertight, "{sb:?} {sa:?}");
        assert!((sb.volume_mm3 - 400.0).abs() < 0.1, "{sb:?}");
        assert!((sa.volume_mm3 - 600.0).abs() < 0.1, "{sa:?}");
    }

    #[test]
    fn cut_hollow_box_caps_ring() {
        // A box with a box-shaped cavity: the cut outline has a hole.
        let mut outer = cube(10.0);
        let mut inner = cube(4.0);
        inner.transform(|p| p + Vec3::splat(3.0));
        for t in &mut inner.triangles {
            t.swap(1, 2);
        }
        outer.append(&inner, 0);
        let (below, above, ok) = cut(&outer, 2, 5.0, 0);
        assert!(ok);
        let (sb, sa) = (analyze(&below), analyze(&above));
        assert!(sb.watertight && sa.watertight, "{sb:?} {sa:?}");
        assert!((sb.volume_mm3 - (500.0 - 32.0)).abs() < 0.1, "{sb:?}");
    }

    #[test]
    fn splits_to_fit_bed() {
        let mut m = cube(10.0);
        m.transform(|p| p * Vec3::new(1.0, 1.0, 5.0)); // 10 × 10 × 50
        let (parts, ok) = split_to_fit(&m, Vec3::new(100.0, 100.0, 20.0), 0);
        assert!(ok);
        assert_eq!(parts.len(), 3);
        for p in &parts {
            assert!(analyze(p).watertight);
        }
    }

    #[test]
    fn split_to_fit_ignores_zero_negative_and_nan_beds_without_hanging() {
        let m = cube(10.0);
        for bed in [Vec3::ZERO, Vec3::splat(-5.0), Vec3::splat(f32::NAN)] {
            let (parts, ok) = split_to_fit(&m, bed, 0);
            assert!(ok);
            assert_eq!(parts.len(), 1);
        }
    }
}
