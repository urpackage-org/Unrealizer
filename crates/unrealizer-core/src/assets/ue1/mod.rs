// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE1 (Unreal / UT99 / Deus Ex) character deserialization.
//!
//! Reads the `USkeletalMesh` (packed-int16 vertices, one weight per vertex) and
//! `UMeshAnimation` (raw keyframes) objects that together form a UE1 character,
//! flipping ActorX's right-handed Y at the reader boundary so IR is handedness-clean.
//! Field order follows UEViewer `UnMesh1.cpp` / `UnAnim2.cpp`.

mod anim;
pub mod eca;
mod lod_mesh;
pub mod loose_model;
mod mesh;
pub mod unreal_resource;
pub(crate) mod unrealfile;
mod vertex_mesh;

// UE1/UE2 share the `UTexture` reader (the format-code mapping and the
// compressed-mip tail are handled inside `assets::texture` per generation).
pub use crate::assets::texture::{
    read_all_textures, read_texture, read_texture_export, texture_format,
};
pub use lod_mesh::{find_vertex_mesh, read_vertex_mesh_export, VERTEX_MESH_CLASSES};
pub use loose_model::{
    is_loose_model_path, load_loose_asset, load_loose_model, parse_import_script, psk_script_skins,
    script_code_skins, LooseModel,
};
pub use vertex_mesh::read_vertex_mesh;

pub(super) use crate::assets::common::{
    ensure_count, read_fbox, read_fname_text, read_fsphere, read_lazy_count, read_object_ref,
    skip_fixed, skip_property_list,
};

use crate::assets::common::export_class_name;
use crate::error::{ParseError, Result};
use crate::ir::{IrBoneTrack, IrCharacter, IrSkeletalMesh, IrSkeleton};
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

fn is_anim_class(class: &str) -> bool {
    class.eq_ignore_ascii_case("MeshAnimation") || class.eq_ignore_ascii_case("Animation")
}

// Separate packages can spell the same FName differently.
fn animation_bone(skeleton: &IrSkeleton, name: &str) -> Option<usize> {
    skeleton.bone_index(name).or_else(|| {
        let mut matches = skeleton
            .bones
            .iter()
            .enumerate()
            .filter(|(_, bone)| bone.name.eq_ignore_ascii_case(name));
        let (index, _) = matches.next()?;
        matches.next().is_none().then_some(index)
    })
}

/// Returns `true` if `pkg` contains a matching UE1 `SkeletalMesh` export
/// (for `--asset` if specified, or any `SkeletalMesh` when the package has no
/// vertex `LodMesh`/`Mesh` exports).
pub fn has_skeletal_mesh(pkg: &Package, mesh_name: Option<&str>) -> bool {
    match mesh_name {
        Some(name) => pkg.exports.iter().any(|e| {
            e.object_name.eq_ignore_ascii_case(name)
                && (export_class_name(pkg, e).eq_ignore_ascii_case("SkeletalMesh")
                    || eca::is_mesh(pkg, e))
        }),
        None => {
            let has_skel = pkg
                .exports
                .iter()
                .any(|e| export_class_name(pkg, e).eq_ignore_ascii_case("SkeletalMesh"));
            let has_vert = pkg
                .exports
                .iter()
                .any(|e| VERTEX_MESH_CLASSES.contains(&export_class_name(pkg, e).as_str()));
            let has_eca = pkg.exports.iter().any(|e| eca::is_mesh(pkg, e));
            (has_skel || has_eca) && !has_vert
        }
    }
}

/// Read a complete UE1 character closure from a package (skeletal mesh plus its
/// referenced animation, if present). `data` is the raw package byte stream the
/// export offsets index into.
pub fn read_character(pkg: &Package, data: &[u8]) -> Result<IrCharacter> {
    read_character_named(pkg, data, None)
}

/// Read a named UE1 `SkeletalMesh` (or the first one when `mesh_name` is `None`)
/// together with its referenced `MeshAnimation`/`Animation` sequences.
pub fn read_character_named(
    pkg: &Package,
    data: &[u8],
    mesh_name: Option<&str>,
) -> Result<IrCharacter> {
    // UE2-era v83-94 licensee 4-14 player bodies (`ecaMesh`) have their own reader.
    let is_eca = |e: &ExportEntry| {
        eca::is_mesh(pkg, e) && mesh_name.is_none_or(|n| e.object_name.eq_ignore_ascii_case(n))
    };
    let has_skel = || {
        pkg.exports
            .iter()
            .any(|e| export_class_name(pkg, e).eq_ignore_ascii_case("SkeletalMesh"))
    };
    if pkg.exports.iter().any(is_eca) && (mesh_name.is_some() || !has_skel()) {
        return eca::read_character_named(pkg, data, mesh_name);
    }
    let mesh_export = match mesh_name {
        Some(name) => pkg
            .exports
            .iter()
            .find(|e| {
                e.object_name.eq_ignore_ascii_case(name)
                    && export_class_name(pkg, e).eq_ignore_ascii_case("SkeletalMesh")
            })
            .ok_or_else(|| ParseError::MissingExport { name: name.into() })?,
        None => find_export(pkg, "SkeletalMesh")?,
    };
    let (mesh, animation_ref) = mesh::parse_skeletal_mesh(pkg, mesh_export, data, true)?;

    let mut character = character_from_mesh(mesh);

    // Resolve the referenced UMeshAnimation / UAnimation (positive = 1-based export index).
    if animation_ref > 0 {
        let anim_index = (animation_ref - 1) as usize;
        if let Some(anim_export) = pkg.exports.get(anim_index) {
            let class = export_class_name(pkg, anim_export);
            if is_anim_class(&class) {
                character.animations =
                    anim::parse_animations(pkg, anim_export, data, &character.skeleton)?;
            }
        }
    }
    if character.animations.is_empty() {
        let mut best: Option<(usize, Vec<_>)> = None;
        for anim_export in pkg
            .exports
            .iter()
            .filter(|e| is_anim_class(&export_class_name(pkg, e)))
        {
            if let Ok(seqs) = anim::parse_animations(pkg, anim_export, data, &character.skeleton) {
                // `parse_animations` keeps only tracks whose bone name exists in `character.skeleton`.
                let max_tracks = seqs
                    .iter()
                    .map(|s| tracked_bones(&s.tracks))
                    .max()
                    .unwrap_or(0);
                // A set made for another body moves the bones it shares and
                // leaves the rest behind: take only one that drives every bone.
                if covers_skeleton(max_tracks, character.skeleton.bone_count())
                    && best.as_ref().is_none_or(|(n, _)| max_tracks > *n)
                {
                    best = Some((max_tracks, seqs));
                }
            }
        }
        if let Some((_, seqs)) = best {
            character.animations = seqs;
        }
    }

    // Physical glTF and FBX exports take a scalar unit conversion. Bake unequal
    // axes once, after loading any animation keys, while leaving origin and
    // rotation unbaked to match uniform UE1 imports.
    if character
        .mesh
        .legacy_placement
        .is_some_and(|p| p.nonuniform())
    {
        bake_nonuniform_scale(&mut character);
    }
    Ok(character)
}

fn bake_nonuniform_scale(out: &mut IrCharacter) {
    let Some(p) = out.mesh.legacy_placement.filter(|p| p.nonuniform()) else {
        return;
    };
    let scale = p.scale_axes();
    out.mesh.legacy_placement = Some(crate::ir::mesh::LegacyMeshPlacement {
        origin: [0.0; 3],
        rotation: [0; 3],
        scale,
    });
    crate::ut2004_port::precision::bake_pawn_placement(out);
    out.mesh.legacy_placement = Some(crate::ir::mesh::LegacyMeshPlacement {
        origin: [
            p.origin[0] * scale[0],
            p.origin[1] * scale[1],
            p.origin[2] * scale[2],
        ],
        rotation: p.rotation,
        scale: [1.0, 1.0, 1.0],
    });
}

fn character_from_mesh(mesh: IrSkeletalMesh) -> IrCharacter {
    let mut character = IrCharacter::new(mesh.name.clone());
    character.skeleton = mesh.skeleton.clone();
    character.mesh = mesh;
    character
}

fn tracked_bones(tracks: &[IrBoneTrack]) -> usize {
    tracks
        .iter()
        .map(|t| t.bone)
        .collect::<std::collections::HashSet<_>>()
        .len()
}

/// True when a borrowed animation set has a track for every bone of a
/// non-empty skeleton.
fn covers_skeleton(tracks: usize, bones: usize) -> bool {
    tracks > 0 && tracks >= bones
}

/// Read just the skeletal mesh (for standalone mesh export).
pub fn read_skeletal_mesh(pkg: &Package, data: &[u8]) -> Result<IrSkeletalMesh> {
    let export = find_export(pkg, "SkeletalMesh")?;
    read_skeletal_mesh_export(pkg, export, data)
}

/// Read the selected UE1 `SkeletalMesh` export.
pub fn read_skeletal_mesh_export(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Result<IrSkeletalMesh> {
    read_mesh_export(pkg, export, data, true)
}

pub(crate) fn read_static_skeletal_mesh_export(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Result<IrSkeletalMesh> {
    read_mesh_export(pkg, export, data, false)
}

fn read_mesh_export(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    skinned: bool,
) -> Result<IrSkeletalMesh> {
    let (mesh, _) = mesh::parse_skeletal_mesh(pkg, export, data, skinned)?;
    if mesh.legacy_placement.is_some_and(|p| p.nonuniform()) {
        let mut character = character_from_mesh(mesh);
        bake_nonuniform_scale(&mut character);
        Ok(character.mesh)
    } else {
        Ok(mesh)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_borrowed_animation_set_must_drive_every_bone() {
        assert!(covers_skeleton(89, 89));
        // 87 of 89 bone names match: another body's set.
        assert!(!covers_skeleton(87, 89));
        assert!(!covers_skeleton(0, 0));
    }

    #[test]
    fn duplicate_tracks_do_not_cover_missing_bones() {
        let covers =
            |indices: [usize; 3]| covers_skeleton(tracked_bones(&indices.map(IrBoneTrack::new)), 3);
        assert!(!covers([0, 1, 1]));
        assert!(covers([0, 1, 2]));
    }

    #[test]
    fn recognizes_animation_class_aliases() {
        assert!(is_anim_class("MeshAnimation"));
        assert!(is_anim_class("Animation"));
        assert!(!is_anim_class("SkeletalMesh"));
    }
}
