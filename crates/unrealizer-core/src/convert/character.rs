//! Character closure loading (Phase A/B).

use crate::assets::common::object_name;
use crate::assets::{ue1, ue2};
use crate::error::Result;
use crate::ir::closure::{CharacterClosure, CharacterSource, ClosureManifestEntry};
use crate::ir::material::translate_legacy_to_pbr;
use crate::ir::{IrCharacter, IrTexture};
use crate::package::{ObjectRef, Package};

/// Load a named UE2 skeletal character plus per-slot textures from extra packages.
pub fn load_ue2_closure(
    source: CharacterSource,
    pkg: &Package,
    data: &[u8],
    mesh_name: Option<&str>,
    skin_packages: &[(&Package, &[u8])],
) -> Result<CharacterClosure> {
    let character = ue2::read_character_named(pkg, data, mesh_name)?;
    let mut closure = CharacterClosure::new(source, character);

    closure.manifest.entries.push(ClosureManifestEntry {
        source_name: closure.character.name.clone(),
        source_class: "SkeletalMesh".into(),
        required: true,
        target_name: Some(closure.character.name.clone()),
        status: "resolved".into(),
    });

    if !closure.character.animations.is_empty() {
        closure.manifest.entries.push(ClosureManifestEntry {
            source_name: closure
                .character
                .animations
                .first()
                .map(|a| a.name.clone())
                .unwrap_or_else(|| "MeshAnimation".into()),
            source_class: "MeshAnimation".into(),
            required: true,
            target_name: None,
            status: "resolved".into(),
        });
    }

    resolve_slot_textures(&mut closure, pkg, data, skin_packages);
    Ok(closure)
}

/// Load a named UE1 vertex-animated mesh (`LodMesh` / `Mesh`: UT99 weapons,
/// pickups and player models) plus per-slot textures. Textures are looked
/// up in the mesh package first, then in `extra_packages`.
pub fn load_ue1_vertex_closure(
    source: CharacterSource,
    pkg: &Package,
    data: &[u8],
    mesh_name: Option<&str>,
    extra_packages: &[(&Package, &[u8])],
) -> Result<CharacterClosure> {
    let export = ue1::find_vertex_mesh(pkg, mesh_name)?;
    let class = crate::assets::common::export_class_name(pkg, export);
    let mesh = ue1::read_vertex_mesh_export(pkg, export, data)?;
    let mut character = IrCharacter::new(mesh.name.clone());
    character.skeleton = mesh.skeleton.clone();
    character.mesh = mesh;
    character.sync_mesh_skeleton();
    let mut closure = CharacterClosure::new(source, character);
    closure.manifest.entries.push(ClosureManifestEntry {
        source_name: closure.character.name.clone(),
        source_class: class,
        required: true,
        target_name: Some(closure.character.name.clone()),
        status: "resolved".into(),
    });
    closure.report.preserve(format!(
        "vertex animation: {} frames as morph targets, {} sequences",
        closure.character.mesh.morph_targets.len() + 1,
        closure.character.mesh.morph_sequences.len()
    ));
    resolve_slot_textures(&mut closure, pkg, data, extra_packages);
    Ok(closure)
}

/// Resolve each mesh material slot's texture (mesh package first, then the
/// extra packages) and build its PBR material.
fn resolve_slot_textures(
    closure: &mut CharacterClosure,
    pkg: &Package,
    data: &[u8],
    skin_packages: &[(&Package, &[u8])],
) {
    let slot_count = closure.character.mesh.materials.len();
    closure.textures = Vec::with_capacity(slot_count);
    closure.materials = Vec::with_capacity(slot_count);

    for (i, slot) in closure.character.mesh.materials.iter().enumerate() {
        let tex_name = object_name(pkg, ObjectRef::from_raw(slot.texture_ref));
        let resolved = resolve_texture(&tex_name, pkg, data, skin_packages);
        let status = if resolved.is_some() {
            "resolved"
        } else {
            "unresolved"
        };
        closure.manifest.entries.push(ClosureManifestEntry {
            source_name: tex_name.clone(),
            source_class: "Texture".into(),
            required: false,
            target_name: resolved.as_ref().map(|t| t.name.clone()),
            status: status.into(),
        });
        let mut material = translate_legacy_to_pbr(
            &format!("slot_{i}_{tex_name}"),
            resolved.clone(),
            None,
            None,
            slot.poly_flags,
            false,
        );
        if material.base_color_map.is_none() && !tex_name.starts_with('<') {
            material.base_color_map = Some(tex_name);
        }
        closure.report.defaulted("roughness 0.8");
        closure.report.defaulted("metallic 0.0");
        closure.materials.push(Some(material));
        closure.textures.push(resolved);
    }

}

fn resolve_texture(
    name: &str,
    pkg: &Package,
    data: &[u8],
    extra: &[(&Package, &[u8])],
) -> Option<IrTexture> {
    if name.starts_with('<') {
        return None;
    }
    if let Ok(t) = pkg.texture_by_name(name, data) {
        return Some(t);
    }
    for (p, bytes) in extra {
        if let Ok(t) = p.texture_by_name(name, bytes) {
            return Some(t);
        }
    }
    None
}
