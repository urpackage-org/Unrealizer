#![no_main]

use arbitrary::Arbitrary;
use glam::Vec3;
use libfuzzer_sys::fuzz_target;
use unrealizer_print::cut::{cut, split_to_fit};
use unrealizer_print::model::Mesh;
use unrealizer_print::solid::{voxel_size, SolidOptions};

#[derive(Arbitrary, Debug)]
struct PrintInput {
    points: Vec<[f32; 3]>,
    tris: Vec<[u8; 3]>,
    axis: u8,
    at: f32,
    bed: [f32; 3],
    voxel_mm: Option<f32>,
    thicken_mm: f32,
}

fuzz_target!(|input: PrintInput| {
    if input.points.is_empty() || input.points.len() > 64 || input.tris.is_empty() {
        return;
    }
    let positions: Vec<Vec3> = input
        .points
        .into_iter()
        .map(|p| {
            Vec3::new(
                if p[0].is_finite() {
                    p[0].clamp(-1e4, 1e4)
                } else {
                    0.0
                },
                if p[1].is_finite() {
                    p[1].clamp(-1e4, 1e4)
                } else {
                    0.0
                },
                if p[2].is_finite() {
                    p[2].clamp(-1e4, 1e4)
                } else {
                    0.0
                },
            )
        })
        .collect();
    let n = positions.len() as u32;
    let triangles: Vec<[u32; 3]> = input
        .tris
        .into_iter()
        .take(64)
        .map(|t| [(t[0] as u32) % n, (t[1] as u32) % n, (t[2] as u32) % n])
        .collect();
    let mesh = Mesh {
        material: vec![0; triangles.len()],
        positions,
        triangles,
        ..Default::default()
    };
    let _ = cut(&mesh, (input.axis % 3) as usize, input.at, 0);
    let _ = split_to_fit(&mesh, Vec3::from_array(input.bed), 0);
    let _ = voxel_size(
        &mesh,
        &SolidOptions {
            voxel_mm: input.voxel_mm,
            thicken_mm: input.thicken_mm,
            ..Default::default()
        },
    );
});
