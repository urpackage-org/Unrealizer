//! UE1 (Unreal / UT99 / Deus Ex) character deserialization.
//!
//! Reads the `USkeletalMesh` (packed-int16 vertices, one weight per vertex) and
//! `UMeshAnimation` (raw keyframes) objects that together form a UE1 character,
//! applying the UE1 X-mirror at the reader boundary so IR is handedness-clean.
//! Field order follows UEViewer `UnMesh1.cpp` / `UnAnim2.cpp`.

mod anim;
mod lod_mesh;
mod mesh;
mod vertex_mesh;

// UE1/UE2 share the `UTexture` reader (the format-code mapping and the
// compressed-mip tail are handled inside `assets::texture` per generation).
pub use crate::assets::texture::{
    read_all_textures, read_texture, read_texture_export, texture_format,
};
pub use lod_mesh::{find_vertex_mesh, read_vertex_mesh_export, VERTEX_MESH_CLASSES};
pub use vertex_mesh::read_vertex_mesh;

pub(super) use crate::assets::common::{
    ensure_count, read_fbox, read_fname_text, read_fsphere, read_lazy_count, read_object_ref,
    skip_fixed, skip_property_list,
};

use crate::assets::common::export_class_name;
use crate::error::{ParseError, Result};
use crate::ir::IrCharacter;
use crate::package::{ExportEntry, Package};

/// Find the first export whose class name matches (exact, case-insensitive).
fn find_export<'a>(pkg: &'a Package, class: &str) -> Result<&'a ExportEntry> {
    pkg.exports
        .iter()
        .find(|e| export_class_name(pkg, e).eq_ignore_ascii_case(class))
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: format!("no {class} export found in package"),
        })
}

/// Read a complete UE1 character closure from a package (skeletal mesh plus its
/// referenced animation, if present). `data` is the raw package byte stream the
/// export offsets index into.
pub fn read_character(pkg: &Package, data: &[u8]) -> Result<IrCharacter> {
    let mesh_export = find_export(pkg, "SkeletalMesh")?;
    let (mesh, animation_ref) = mesh::parse_skeletal_mesh(pkg, mesh_export, data)?;

    let mut character = IrCharacter::new(mesh.name.clone());
    character.skeleton = mesh.skeleton.clone();
    character.mesh = mesh.clone();
    character.sync_mesh_skeleton();

    // Resolve the referenced UMeshAnimation (positive = export index).
    if animation_ref > 0 {
        let anim_index = (animation_ref - 1) as usize;
        if anim_index < pkg.exports.len() {
            let anim_export = &pkg.exports[anim_index];
            let class = export_class_name(pkg, anim_export);
            if class.eq_ignore_ascii_case("MeshAnimation") {
                character.animations =
                    anim::parse_animations(pkg, anim_export, data, &character.skeleton)?;
            }
        }
    }

    Ok(character)
}

/// Read just the skeletal mesh (for standalone mesh export).
pub fn read_skeletal_mesh(pkg: &Package, data: &[u8]) -> Result<crate::ir::IrSkeletalMesh> {
    let export = find_export(pkg, "SkeletalMesh")?;
    let (mesh, _) = mesh::parse_skeletal_mesh(pkg, export, data)?;
    Ok(mesh)
}
