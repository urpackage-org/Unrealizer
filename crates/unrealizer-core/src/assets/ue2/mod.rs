// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE2 (UT2003 / UT2004) character deserialization.
//!
//! Reads the `USkeletalMesh` (float positions/UVs, `FVertInfluence` skinning,
//! soft+rigid `FStaticLODModel` sections) and `UMeshAnimation` (raw keyframes)
//! objects that together form a UE2 character. UE2 packages store the mesh
//! already flipped from ActorX's axes (UE1 packages do not), so coordinates
//! enter IR as-is. Field order follows UEViewer `UnMesh2.h` / `UnMesh2.cpp` /
//! `UnAnim2.cpp`.

mod anim;
pub mod material;
mod mesh;
mod static_mesh;
pub mod uc2_skins;
pub mod xpr;

// UE1/UE2 share the `UTexture` reader (see `assets::texture`).
pub use crate::assets::texture::{
    read_all_textures, read_texture, read_texture_export, texture_format,
};

pub(super) use crate::assets::common::{
    ensure_count, read_fbox, read_fname_text, read_fsphere, read_lazy_count, read_object_ref,
    skip_fixed, skip_property_list,
};

use crate::assets::common::{export_class_name, import_path};
use crate::error::{ParseError, Result};
use crate::ir::IrCharacter;
use crate::package::{ExportEntry, ObjectRef, Package};

use anim::parse_animations;
pub(crate) use anim::parse_animations_reporting;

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

/// Read a complete UE2 character closure from a package (skeletal mesh plus its
/// referenced animation, if present). `data` is the raw package byte stream the
/// export offsets index into.
pub fn read_character(pkg: &Package, data: &[u8]) -> Result<IrCharacter> {
    read_character_named(pkg, data, None)
}

/// Read a UE2 character, optionally selecting a skeletal-mesh export by name.
pub fn read_character_named(
    pkg: &Package,
    data: &[u8],
    mesh_name: Option<&str>,
) -> Result<IrCharacter> {
    // Early UE3 (v180..=194) has UE2 package tables but UE3 objects.
    if pkg.header.is_early_ue3_proto() {
        return crate::assets::ue3::read_character_named(pkg, data, mesh_name);
    }
    let (mut character, animation) = read_character_mesh(pkg, data, mesh_name)?;
    if let Some(export) = animation {
        character.animations = parse_animations(pkg, export, data, &character.skeleton)?;
    }
    Ok(character)
}

/// Read the mesh and locate its linked animation without decoding the tracks.
pub(crate) fn read_character_mesh<'a>(
    pkg: &'a Package,
    data: &[u8],
    mesh_name: Option<&str>,
) -> Result<(IrCharacter, Option<&'a ExportEntry>)> {
    read_character_mesh_at(pkg, data, mesh_name, None)
}

/// Like [`read_character_mesh`], preferring `export_index` when it matches.
pub(crate) fn read_character_mesh_at<'a>(
    pkg: &'a Package,
    data: &[u8],
    mesh_name: Option<&str>,
    export_index: Option<usize>,
) -> Result<(IrCharacter, Option<&'a ExportEntry>)> {
    let is_mesh = |e: &ExportEntry| {
        export_class_name(pkg, e).eq_ignore_ascii_case("SkeletalMesh")
            && mesh_name.is_none_or(|n| e.object_name.eq_ignore_ascii_case(n))
    };
    let mesh_export = export_index
        .and_then(|i| pkg.exports.get(i))
        .filter(|e| is_mesh(e))
        .or_else(|| {
            if mesh_name.is_some() {
                pkg.exports.iter().find(|e| is_mesh(e))
            } else {
                None
            }
        });
    let mesh_export = match mesh_export {
        Some(export) => export,
        None if mesh_name.is_some() => {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!(
                    "no SkeletalMesh export named {}",
                    mesh_name.unwrap_or_default()
                ),
            })
        }
        None => find_export(pkg, "SkeletalMesh")?,
    };
    let (mesh, animation_ref) = mesh::parse_skeletal_mesh(pkg, mesh_export, data)?;

    let mut character = IrCharacter::new(mesh.name.clone());
    character.skeleton = mesh.skeleton.clone();
    character.mesh = mesh.clone();
    character.sync_mesh_skeleton();

    // Resolve the referenced UMeshAnimation (positive = export index).
    let animation = if animation_ref > 0 {
        pkg.exports
            .get((animation_ref - 1) as usize)
            .filter(|export| export_class_name(pkg, export).eq_ignore_ascii_case("MeshAnimation"))
    } else {
        if animation_ref < 0 {
            character.external_animation = import_path(pkg, animation_ref.unsigned_abs() - 1);
        }
        None
    };

    Ok((character, animation))
}

/// Read a named `UMeshAnimation` export and map its tracks onto `skeleton` by
/// bone name. UT2004 species link animation sets to meshes at run time
/// (`LinkSkelAnim`), so a set often lives in a different package from the mesh.
pub fn read_animation_set(
    pkg: &Package,
    data: &[u8],
    name: &str,
    skeleton: &crate::ir::IrSkeleton,
) -> Result<Vec<crate::ir::IrAnimSequence>> {
    anim::parse_animations(pkg, animation_export(pkg, name)?, data, skeleton)
}

/// Automatic links can keep the valid clips even if another clip is ambiguous.
pub(crate) fn read_animation_set_reporting(
    pkg: &Package,
    data: &[u8],
    name: &str,
    skeleton: &crate::ir::IrSkeleton,
    report: &mut crate::ir::fidelity::FidelityReport,
) -> Result<Vec<crate::ir::IrAnimSequence>> {
    parse_animations_reporting(pkg, animation_export(pkg, name)?, data, skeleton, report)
}

fn animation_export<'a>(pkg: &'a Package, name: &str) -> Result<&'a ExportEntry> {
    let (groups, short) = name
        .rsplit_once('.')
        .map_or((None, name), |(g, n)| (Some(g), n));
    pkg.exports
        .iter()
        .find(|e| {
            if !e.object_name.eq_ignore_ascii_case(short)
                || !export_class_name(pkg, e).eq_ignore_ascii_case("MeshAnimation")
            {
                return false;
            }
            let Some(groups) = groups else { return true };
            let mut outer = e.outer;
            for group in groups.rsplit('.') {
                let ObjectRef::Export(i) = outer else {
                    return false;
                };
                let Some(parent) = pkg.exports.get(i as usize) else {
                    return false;
                };
                if !parent.object_name.eq_ignore_ascii_case(group) {
                    return false;
                }
                outer = parent.outer;
            }
            outer == ObjectRef::Null
        })
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: format!("no MeshAnimation export named {name}"),
        })
}

/// Name of the `MeshAnimation` export a skeletal mesh links to (its default
/// animation set), if it links to one in the same package.
pub fn mesh_animation_name(pkg: &Package, data: &[u8], mesh_name: &str) -> Result<Option<String>> {
    let export = pkg
        .exports
        .iter()
        .find(|e| {
            e.object_name.eq_ignore_ascii_case(mesh_name)
                && export_class_name(pkg, e).eq_ignore_ascii_case("SkeletalMesh")
        })
        .ok_or_else(|| ParseError::MissingExport {
            name: mesh_name.to_string(),
        })?;
    let (_, animation_ref) = mesh::parse_skeletal_mesh(pkg, export, data)?;
    Ok((animation_ref > 0)
        .then(|| pkg.exports.get((animation_ref - 1) as usize))
        .flatten()
        .map(|e| e.object_name.clone()))
}

/// Read just the skeletal mesh (for standalone mesh export).
pub fn read_skeletal_mesh(pkg: &Package, data: &[u8]) -> Result<crate::ir::IrSkeletalMesh> {
    let export = find_export(pkg, "SkeletalMesh")?;
    let (mesh, _) = mesh::parse_skeletal_mesh(pkg, export, data)?;
    Ok(mesh)
}

/// Read one UE2 `SkeletalMesh` export (used by map `SkeletalMeshActor` placements).
pub fn read_skeletal_mesh_export(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Result<crate::ir::IrSkeletalMesh> {
    let (mesh, _) = mesh::parse_skeletal_mesh(pkg, export, data)?;
    Ok(mesh)
}

/// Locate the `FMeshMaterial.TextureIndex` offsets inside a UE2 `SkeletalMesh`.
pub fn skeletal_mesh_material_offsets(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Result<(usize, mesh::MaterialOffsets)> {
    mesh::skeletal_mesh_material_offsets(pkg, export, data)
}

/// Read a standalone UE2 `StaticMesh` export (for static-mesh export).
pub fn read_static_mesh(pkg: &Package, data: &[u8]) -> Result<crate::ir::IrSkeletalMesh> {
    let export = find_export(pkg, "StaticMesh")?;
    static_mesh::parse_static_mesh(pkg, export, data)
}

/// Read one UE2 `StaticMesh` export (a map's static mesh actors name theirs).
pub fn read_static_mesh_export(
    pkg: &Package,
    export: &crate::package::ExportEntry,
    data: &[u8],
) -> Result<crate::ir::IrSkeletalMesh> {
    static_mesh::parse_static_mesh(pkg, export, data)
}

pub(super) use static_mesh::read_uc1_linear_static_mesh;

#[test]
fn animation_set_matches_group_and_short_names() {
    let mut pkg = Package::parse(&crate::package::build_minimal_ue1_package()).unwrap();
    pkg.header.generation = crate::package::EngineGeneration::Ue2;
    pkg.header.version = 128;
    pkg.names[0].name = "None".into();
    pkg.names[1].name = "Sprint".into();
    pkg.imports[0].object_name = "MeshAnimation".into();
    let mut run = pkg.exports[0].clone();
    run.object_name = "Run".into();
    let mut data = vec![0; 8]; // first group has no sequences
    run.serial_size = data.len() as i64;
    for (i, group) in ["Other", "Movement"].iter().enumerate() {
        let mut parent = run.clone();
        parent.class = ObjectRef::Null;
        parent.object_name = group.to_string();
        parent.outer = ObjectRef::Null;
        run.outer = ObjectRef::Export(pkg.exports.len() as u32);
        pkg.exports.push(parent);
        if i == 1 {
            run.serial_offset = data.len() as i64;
            data.extend([0, 0, 0, 0, 0, 0, 1]); // None, version, no bones, one move
            data.extend([0; 24 + 2 + 7]); // motion header, empty arrays and root track
            data.extend([1, 0, 0, 0, 0, 1, 0]); // one sequence, f28, Sprint, no groups
            data.extend([0; 13]); // start, frame count, no notifies, rate
            run.serial_size = data.len() as i64 - run.serial_offset;
        }
        pkg.exports.push(run.clone());
    }
    let read = |name| read_animation_set(&pkg, &data, name, &crate::ir::IrSkeleton::new());
    assert_eq!(read("movement.Run").unwrap()[0].name, "Sprint");
    assert!(read("Run").unwrap().is_empty());
    assert!(read("Missing.Run").is_err());
}
