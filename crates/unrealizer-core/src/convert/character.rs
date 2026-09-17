//! Character closure loading (Phase A/B).

use crate::assets::common::object_name;
use crate::assets::ue2;
use crate::error::Result;
use crate::ir::closure::{CharacterClosure, CharacterSource, ClosureManifestEntry};
use crate::ir::material::translate_legacy_to_pbr;
use crate::ir::IrTexture;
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

    Ok(closure)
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
