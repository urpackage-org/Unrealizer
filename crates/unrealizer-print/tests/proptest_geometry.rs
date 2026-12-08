// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Property-based invariants for 3D-print cutting, bed splitting, and voxel sizing.

use glam::Vec3;
use proptest::prelude::*;
use unrealizer_print::cut::{cut, split_to_fit};
use unrealizer_print::model::Mesh;
use unrealizer_print::solid::{voxel_size, SolidOptions};

fn box_mesh(scale: Vec3) -> Mesh {
    let positions = vec![
        Vec3::new(0.0, 0.0, 0.0) * scale,
        Vec3::new(1.0, 0.0, 0.0) * scale,
        Vec3::new(1.0, 1.0, 0.0) * scale,
        Vec3::new(0.0, 1.0, 0.0) * scale,
        Vec3::new(0.0, 0.0, 1.0) * scale,
        Vec3::new(1.0, 0.0, 1.0) * scale,
        Vec3::new(1.0, 1.0, 1.0) * scale,
        Vec3::new(0.0, 1.0, 1.0) * scale,
    ];
    let triangles = vec![
        [0, 2, 1],
        [0, 3, 2],
        [4, 5, 6],
        [4, 6, 7],
        [0, 1, 5],
        [0, 5, 4],
        [1, 2, 6],
        [1, 6, 5],
        [2, 3, 7],
        [2, 7, 6],
        [3, 0, 4],
        [3, 4, 7],
    ];
    Mesh {
        material: vec![0; triangles.len()],
        positions,
        triangles,
        ..Default::default()
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        cases: 64,
        ..ProptestConfig::default()
    })]

    #[test]
    fn split_to_fit_handles_any_bed_without_hanging(
        bx in prop::num::f32::ANY,
        by in prop::num::f32::ANY,
        bz in prop::num::f32::ANY,
    ) {
        let m = box_mesh(Vec3::new(10.0, 20.0, 30.0));
        let (parts, _) = split_to_fit(&m, Vec3::new(bx, by, bz), 0);
        prop_assert!(!parts.is_empty());
        prop_assert!(parts.len() <= 64);
    }

    #[test]
    fn split_to_fit_positive_bed_keeps_every_part_under_limit(
        bx in 10.0f32..80.0,
        by in 10.0f32..80.0,
        bz in 10.0f32..80.0,
    ) {
        let m = box_mesh(Vec3::new(12.0, 18.0, 24.0));
        let bed = Vec3::new(bx, by, bz);
        let (parts, ok) = split_to_fit(&m, bed, 0);
        prop_assert!(ok);
        prop_assert!(!parts.is_empty());
        let limit = bed * 0.95 + Vec3::splat(0.05);
        for part in parts {
            if let Some((lo, hi)) = part.bounds() {
                let ext = hi - lo;
                prop_assert!(ext.x <= limit.x && ext.y <= limit.y && ext.z <= limit.z, "ext={ext:?} bed={bed:?}");
            }
        }
    }

    #[test]
    fn cut_arbitrary_plane_never_panics(
        axis in 0usize..3,
        at in -100.0f32..100.0,
    ) {
        let m = box_mesh(Vec3::splat(10.0));
        let _ = cut(&m, axis, at, 0);
    }

    #[test]
    fn voxel_size_always_terminates_positive_finite(
        use_custom in any::<bool>(),
        voxel_mm in prop::num::f32::ANY,
        thicken_mm in prop::num::f32::ANY,
    ) {
        let m = box_mesh(Vec3::new(20.0, 20.0, 50.0));
        let opts = SolidOptions {
            voxel_mm: use_custom.then_some(voxel_mm),
            thicken_mm,
            ..Default::default()
        };
        let v = voxel_size(&m, &opts);
        prop_assert!(v.is_finite() && v > 0.0, "got voxel size {v}");
    }
}
