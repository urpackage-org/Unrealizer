// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Export formats. glTF 2.0 is the primary universal export, FBX 7.4 the
//! DCC-interchange alternative; PSK (ActorX) feeds UnrealEd / `ucc` imports
//! for UE2-UE3 games.

mod anim_resample;
pub mod ase;
mod curve_resample;
pub mod fbx;
pub mod gltf;
pub mod png;
pub mod psa;
pub mod psk;
pub mod texture;

pub use fbx::export_mesh;
pub use gltf::{
    export_character, export_character_glb, export_mesh as export_mesh_gltf, GltfDocument,
    GltfStats,
};
pub use png::{decode_png_rgba, encode_texture_png};

/// Keep joint indices stable, but evaluate each bind after its parent.
fn bind_order(skeleton: &crate::ir::IrSkeleton) -> crate::error::Result<Vec<usize>> {
    let (order, parents) =
        crate::convert::precision_retarget::convention::safe_topo_order(skeleton);
    for (bone, parent) in skeleton.bones.iter().zip(parents) {
        if bone.parent != parent.map_or(-1, |p| p as i32) {
            return Err(crate::error::ParseError::InvalidData {
                offset: 0,
                message: format!(
                    "invalid or cyclic parent {} for bone {}",
                    bone.parent, bone.name
                ),
            });
        }
    }
    Ok(order)
}

fn bind_rotation(q: [f32; 4]) -> [f32; 4] {
    // Preserve the exact components of already unit-length rotations.
    if (q.iter().map(|v| v * v).sum::<f32>() - 1.0).abs() <= 1e-5 {
        q
    } else {
        anim_resample::quat_normalize_safe(q)
    }
}

/// Some indexed meshes have no explicit material sections.
fn section_indices(mesh: &crate::ir::IrSkeletalMesh) -> impl Iterator<Item = (i32, &[u32])> {
    let implicit = mesh
        .sections
        .is_empty()
        .then_some((0, mesh.indices.as_slice()));
    implicit
        .into_iter()
        .chain(mesh.sections.iter().map(|section| {
            let start = (section.first_index as usize).min(mesh.indices.len());
            let end = start
                .saturating_add(section.index_count as usize)
                .min(mesh.indices.len());
            (section.material_index, &mesh.indices[start..end])
        }))
        .filter(|(_, indices)| !indices.is_empty())
}
