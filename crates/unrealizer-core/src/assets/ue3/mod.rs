// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE3 (UDK / UT3 / late UE3 titles) character deserialization.
//!
//! Reads a `USkeletalMesh` (GPU-vertex-stream LOD geometry + embedded
//! reference skeleton) and the `UAnimSet`/`UAnimSequence` objects that
//! reference it, decompressing animation tracks through the ACF codecs. Field
//! order follows UEViewer `UnMesh3.cpp` / `UnAnim3.cpp` / `UnMeshTypes.h`.

mod anim;
pub mod early;
pub mod level;
pub mod material;
pub(crate) mod mesh;
pub mod physics;
pub(crate) mod props;
pub mod static_mesh;
pub mod texture;

use crate::assets::common::export_class_name;
use crate::error::{ParseError, Result};
use crate::ir::IrCharacter;
use crate::package::{ExportEntry, Package};

pub(super) use crate::assets::common::read_fname_text as read_fname;

/// Find the first export whose class name matches (case-insensitive).
fn find_export<'a>(pkg: &'a Package, class: &str) -> Result<&'a ExportEntry> {
    pkg.exports
        .iter()
        .find(|e| export_class_name(pkg, e).eq_ignore_ascii_case(class))
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: format!("no {class} export found in package"),
        })
}

/// Read a complete UE3 character closure: the skeletal mesh (with its embedded
/// skeleton) plus any animations referenced by an `AnimSet` in the package.
/// `data` is the raw package byte stream the export offsets index into.
pub fn read_character(pkg: &Package, data: &[u8]) -> Result<IrCharacter> {
    read_character_named(pkg, data, None)
}

/// [`read_character`], optionally selecting a skeletal-mesh export by name.
pub fn read_character_named(
    pkg: &Package,
    data: &[u8],
    mesh_name: Option<&str>,
) -> Result<IrCharacter> {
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
    let mesh = mesh::parse_skeletal_mesh(pkg, mesh_export, data)?;

    let mut character = IrCharacter::new(mesh.name.clone());
    character.skeleton = mesh.skeleton.clone();
    character.mesh = mesh;
    character.sync_mesh_skeleton();

    let skeleton = &character.skeleton;
    let mut first = None;
    let mut matched = false;
    for set in pkg
        .exports
        .iter()
        .filter(|e| export_class_name(pkg, e).eq_ignore_ascii_case("AnimSet"))
    {
        first.get_or_insert(set);
        // Match load_ue3_closure, including early sets with extra finger bones.
        let fits = anim_set_track_bones(pkg, set, data).is_ok_and(|bones| {
            !bones.is_empty()
                && (bones.iter().all(|b| skeleton.bone_index(b).is_some())
                    || (pkg.header.is_early_ue3_proto()
                        && skeleton.bone_index(&bones[0]) == Some(0)))
        });
        if fits {
            matched = true;
            let sequences = read_anim_set(pkg, set, data, skeleton)?;
            let repeated = sequences
                .iter()
                .filter(|s| character.animations.iter().any(|a| a.name == s.name))
                .count();
            if repeated > 0 {
                tracing::warn!(
                    "UE3 AnimSet {} repeats {repeated} clip name(s) of an earlier set; both are kept",
                    set.object_name
                );
            }
            character.animations.extend(sequences);
        }
    }
    if let Some(set) = first.filter(|_| !matched) {
        character.animations = read_anim_set(pkg, set, data, skeleton)?;
    }

    Ok(character)
}

/// Read just the skeletal mesh (for standalone mesh export).
pub fn read_skeletal_mesh(pkg: &Package, data: &[u8]) -> Result<crate::ir::IrSkeletalMesh> {
    let export = find_export(pkg, "SkeletalMesh")?;
    mesh::parse_skeletal_mesh(pkg, export, data)
}

/// Read one named `SkeletalMesh` export (a weapon package holds several:
/// first-person, third-person, pickup).
pub fn read_skeletal_mesh_export(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Result<crate::ir::IrSkeletalMesh> {
    mesh::parse_skeletal_mesh(pkg, export, data)
}

/// Read the sequences of one `AnimSet` export against `skeleton`.
pub fn read_anim_set(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    skeleton: &crate::ir::IrSkeleton,
) -> Result<Vec<crate::ir::IrAnimSequence>> {
    anim::parse_animations(pkg, export, data, skeleton)
}

/// The `TrackBoneNames` of one `AnimSet` export (the bones its sequences
/// animate, in track order).
pub fn anim_set_track_bones(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Result<Vec<String>> {
    anim::track_bone_names(pkg, export, data)
}
