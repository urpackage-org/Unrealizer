// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Wall-thickness check: from every face, cast a ray straight into the
//! material and measure how far it travels before leaving again.

use serde::Serialize;

use crate::bvh::Bvh;
use crate::model::Mesh;

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ThicknessReport {
    /// The minimum wall the check used.
    pub min_wall_mm: f32,
    /// Thinnest wall measured (0 if nothing could be measured).
    pub thinnest_mm: f32,
    /// Share of the surface area thinner than `min_wall_mm`, in percent.
    pub thin_area_percent: f32,
    /// Triangles thinner than `min_wall_mm` (for highlighting).
    #[serde(skip)]
    pub thin_triangles: Vec<u32>,
}

impl ThicknessReport {
    pub fn ok(&self) -> bool {
        self.thin_area_percent < 0.5
    }
}

/// Measure wall thickness against `min_wall_mm`. Expects outward normals
/// (run [`crate::repair::orient`] first).
pub fn check(mesh: &Mesh, min_wall_mm: f32) -> ThicknessReport {
    let bvh = Bvh::new(mesh);
    // Separate outward pieces can overlap (feet in a base). An inward
    // shell, however, bounds the same wall as its enclosing piece.
    let (piece, count) = crate::repair::pieces(mesh);
    let mut volumes = vec![0.0; count];
    if count > 1 {
        for (t, tri) in mesh.triangles.iter().enumerate() {
            let [a, b, c] = tri.map(|i| mesh.positions[i as usize].as_dvec3());
            volumes[piece[t] as usize] += a.dot(b.cross(c));
        }
    }
    let inward = |t: usize| volumes[piece[t] as usize] < 0.0;
    let mut thinnest = f32::INFINITY;
    let mut thin_area = 0.0f32;
    let mut total_area = 0.0f32;
    let mut thin = Vec::new();
    for t in 0..mesh.triangles.len() {
        let area = mesh.area(t);
        total_area += area;
        let n = mesh.normal(t);
        if n == glam::Vec3::ZERO {
            continue;
        }
        let c = (mesh.corner(t, 0) + mesh.corner(t, 1) + mesh.corner(t, 2)) / 3.0;
        let dir = -n;
        let origin = c + dir * 1e-4;
        // Only count faces the ray leaves through (their normal points along
        // the ray), so neighbouring faces at a crease do not read as thin.
        let hit = bvh.raycast(origin, dir, min_wall_mm * 4.0, |o| {
            o as usize != t
                && (piece[o as usize] == piece[t] || inward(t) || inward(o as usize))
                && mesh.normal(o as usize).dot(dir) > 0.1
        });
        if let Some((d, _)) = hit {
            let d = d + 1e-4;
            thinnest = thinnest.min(d);
            // A wall exactly at the minimum can round just below it.
            if d < min_wall_mm - 1e-5 {
                thin_area += area;
                thin.push(t as u32);
            }
        }
    }
    ThicknessReport {
        min_wall_mm,
        thinnest_mm: if thinnest.is_finite() { thinnest } else { 0.0 },
        thin_area_percent: if total_area > 0.0 {
            thin_area / total_area * 100.0
        } else {
            0.0
        },
        thin_triangles: thin,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repair::{tests::split_cube, weld};

    #[test]
    fn cavity_stays_inward_and_counts_as_a_wall() {
        let mut outer = split_cube(false);
        weld(&mut outer, 1e-4);
        outer.transform(|p| p * 10.0);
        let mut inner = outer.clone();
        inner.transform(|p| p * 0.9 + glam::Vec3::splat(0.5));
        for t in &mut inner.triangles {
            t.swap(1, 2);
        }
        outer.append(&inner, 0);
        assert_eq!(crate::repair::orient(&mut outer), 0);
        assert_eq!(outer.signed_volume(), 271.0);
        let wall = check(&outer, 0.8);
        assert!((wall.thinnest_mm - 0.5).abs() < 1e-5);
        assert_eq!(wall.thin_triangles.len(), 24);
        // In a model with holes, an inside-out part is not a hollow.
        let mut open = outer.retain(|t| t != 0);
        assert!(crate::repair::orient(&mut open) > 0);
    }

    #[test]
    fn walls_at_the_minimum_are_printable() {
        for height in [0.799, 0.8, 0.801] {
            let mut slab = split_cube(false);
            weld(&mut slab, 1e-4);
            slab.transform(|p| p * glam::Vec3::new(10.0, 10.0, height));
            let wall = check(&slab, 0.8);
            assert_eq!(wall.ok(), height >= 0.8, "{wall:?}");
            assert!((wall.thinnest_mm - height).abs() < 1e-6);
        }
    }

    #[test]
    fn slab_is_thin_cube_is_not() {
        let mut cube = split_cube(false);
        weld(&mut cube, 1e-4);
        let mut big = cube.clone();
        big.transform(|p| p * 10.0);
        let r = check(&big, 4.0);
        assert_eq!(r.thin_triangles.len(), 0, "{r:?}");
        assert!((r.thinnest_mm - 10.0).abs() < 1e-3);

        let mut slab = cube;
        slab.transform(|p| p * glam::Vec3::new(10.0, 10.0, 0.4));
        let r = check(&slab, 1.0);
        assert!(r.thin_area_percent > 50.0, "{r:?}");
        assert!((r.thinnest_mm - 0.4).abs() < 1e-3);
    }
}
