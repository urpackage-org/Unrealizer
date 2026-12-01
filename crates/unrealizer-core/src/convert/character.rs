//! Character closure loading (Phase A/B).

use crate::assets::common::export_class_name;
use crate::assets::common::object_name;
use crate::assets::{ue1, ue2, ue3};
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

/// Fill slots left unresolved by [`load_ue2_closure`] by following their
/// materials (Shader, FinalBlend, ...) into packages found in `search_dirs`
/// (e.g. UT2004 `Textures/WeaponSkins.utx` for `Animations/Weapons.ukx`).
pub fn resolve_ue2_slots_from_search(
    closure: &mut CharacterClosure,
    pkg: &Package,
    data: &[u8],
    search_dirs: &[std::path::PathBuf],
) {
    let missing: Vec<usize> = (0..closure.textures.len())
        .filter(|&i| closure.textures[i].is_none())
        .collect();
    if missing.is_empty() {
        return;
    }
    let refs: Vec<(i32, u32)> = missing
        .iter()
        .map(|&i| {
            let m = &closure.character.mesh.materials[i];
            (m.texture_ref, m.poly_flags)
        })
        .collect();
    let mut search = crate::convert::map::PackageSearch::new(search_dirs.to_vec());
    let found = crate::convert::map::resolve_material_refs(pkg, data, &refs, &mut search);
    for (&i, texture) in missing.iter().zip(found) {
        let Some(texture) = texture else { continue };
        let slot = &closure.character.mesh.materials[i];
        closure.materials[i] = Some(translate_legacy_to_pbr(
            &format!("slot_{i}_{}", texture.name),
            Some(texture.clone()),
            None,
            None,
            slot.poly_flags,
            false,
        ));
        closure.manifest.entries.push(ClosureManifestEntry {
            source_name: object_name(pkg, ObjectRef::from_raw(slot.texture_ref)),
            source_class: "Material".into(),
            required: false,
            target_name: Some(texture.name.clone()),
            status: "resolved".into(),
        });
        closure.textures[i] = Some(texture);
    }
}

/// Load a named UE3 skeletal mesh (first one when `mesh_name` is `None`),
/// every `AnimSet` in the package whose tracks all name bones of the mesh's
/// skeleton, and each slot's diffuse texture found through its material.
/// A weapon package holds several meshes (1P, 3P, pickup) and anim sets for
/// each, plus the 1P arms' sets, which this filter leaves out.
pub fn load_ue3_closure(
    source: CharacterSource,
    pkg: &Package,
    data: &[u8],
    mesh_name: Option<&str>,
) -> Result<CharacterClosure> {
    let export = pkg
        .exports
        .iter()
        .filter(|e| export_class_name(pkg, e).eq_ignore_ascii_case("SkeletalMesh"))
        .find(|e| mesh_name.is_none_or(|n| e.object_name.eq_ignore_ascii_case(n)))
        .ok_or_else(|| crate::error::ParseError::MissingExport {
            name: mesh_name.unwrap_or("SkeletalMesh").into(),
        })?;
    let mesh = ue3::read_skeletal_mesh_export(pkg, export, data)?;
    let mut character = IrCharacter::new(mesh.name.clone());
    character.skeleton = mesh.skeleton.clone();
    character.mesh = mesh;
    character.sync_mesh_skeleton();
    let mut closure = CharacterClosure::new(source, character);
    closure.manifest.entries.push(ClosureManifestEntry {
        source_name: closure.character.name.clone(),
        source_class: "SkeletalMesh".into(),
        required: true,
        target_name: Some(closure.character.name.clone()),
        status: "resolved".into(),
    });

    for set in pkg
        .exports
        .iter()
        .filter(|e| export_class_name(pkg, e).eq_ignore_ascii_case("AnimSet"))
    {
        let skeleton = &closure.character.skeleton;
        let fits = ue3::anim_set_track_bones(pkg, set, data).is_ok_and(|bones| {
            !bones.is_empty() && bones.iter().all(|b| skeleton.bone_index(b).is_some())
        });
        if !fits {
            continue;
        }
        let sequences = ue3::read_anim_set(pkg, set, data, skeleton)?;
        closure.manifest.entries.push(ClosureManifestEntry {
            source_name: set.object_name.clone(),
            source_class: "AnimSet".into(),
            required: false,
            target_name: None,
            status: format!("resolved ({} sequences)", sequences.len()),
        });
        closure.character.animations.extend(sequences);
    }
    let sockets = &closure.character.mesh.sockets;
    if !sockets.is_empty() {
        closure.report.preserve(format!(
            "{} sockets as bone child nodes: {}",
            sockets.len(),
            sockets
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    // Slots hold material references; swap in each material's diffuse
    // texture, and keep its normal map.
    closure.normal_textures = closure
        .character
        .mesh
        .materials
        .iter()
        .map(|slot| {
            let normal = ue3::material::normal_texture(pkg, data, slot.texture_ref)?;
            let name = object_name(pkg, ObjectRef::from_raw(normal));
            pkg.texture_by_name(&name, data).ok()?.to_gltf_normal()
        })
        .collect();
    for slot in &mut closure.character.mesh.materials {
        slot.texture_ref = ue3::material::diffuse_texture(pkg, data, slot.texture_ref).unwrap_or(0);
    }
    resolve_slot_textures(&mut closure, pkg, data, &[]);
    Ok(closure)
}

/// Load a named UE1 skeletal character (`SkeletalMesh` + `Animation`/`MeshAnimation`,
/// e.g. UT99 Bonus Pack 4 `SkeletalChars.u`) plus per-slot textures.
pub fn load_ue1_skeletal_closure(
    source: CharacterSource,
    pkg: &Package,
    data: &[u8],
    mesh_name: Option<&str>,
    extra_packages: &[(&Package, &[u8])],
    search_dirs: &[std::path::PathBuf],
) -> Result<CharacterClosure> {
    let character = ue1::read_character_named(pkg, data, mesh_name)?;
    let export_index = pkg
        .exports
        .iter()
        .position(|e| {
            e.object_name.eq_ignore_ascii_case(&character.name)
                && export_class_name(pkg, e).eq_ignore_ascii_case("SkeletalMesh")
        })
        .ok_or_else(|| crate::error::ParseError::MissingExport {
            name: character.name.clone(),
        })?;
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
                .unwrap_or_else(|| "Animation".into()),
            source_class: "Animation".into(),
            required: false,
            target_name: None,
            status: format!(
                "resolved ({} sequences)",
                closure.character.animations.len()
            ),
        });
    }
    finish_ue1_skins(
        &mut closure,
        pkg,
        data,
        export_index,
        extra_packages,
        search_dirs,
    );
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
    search_dirs: &[std::path::PathBuf],
) -> Result<CharacterClosure> {
    let export = ue1::find_vertex_mesh(pkg, mesh_name)?;
    let export_index = pkg
        .exports
        .iter()
        .position(|e| std::ptr::eq(e, export))
        .unwrap_or_default();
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
    finish_ue1_skins(
        &mut closure,
        pkg,
        data,
        export_index,
        extra_packages,
        search_dirs,
    );
    Ok(closure)
}

fn finish_ue1_skins(
    closure: &mut CharacterClosure,
    pkg: &Package,
    data: &[u8],
    export_index: usize,
    extra_packages: &[(&Package, &[u8])],
    search_dirs: &[std::path::PathBuf],
) {
    // Player models keep their textures in the class defaults
    // (`MultiSkins`/`Skin` of the class whose `Mesh` is this mesh), pointing
    // into skin packages that are loaded from the search dirs.
    let mut loaded = Vec::new();
    let skins = class_skins(pkg, data, export_index);
    if let Some(skins) = &skins {
        let mut wanted = Vec::new();
        for slot in &mut closure.character.mesh.materials {
            let skin = usize::try_from(slot.skin_index)
                .ok()
                .and_then(|i| skins.multi.get(i).copied().flatten())
                .or(skins.skin);
            if let Some(r) = skin {
                slot.texture_ref = r.to_raw();
                if let ObjectRef::Import(i) = r {
                    if let Some(top) = top_package(pkg, i) {
                        wanted.push(top);
                    }
                }
            }
        }
        if !wanted.is_empty() {
            closure
                .report
                .preserve(format!("skins from the {} class defaults", skins.class));
        }
        let mut search = crate::convert::map::PackageSearch::new(search_dirs.to_vec());
        wanted.sort();
        wanted.dedup();
        loaded.extend(wanted.iter().filter_map(|name| search.take(name)));
    }
    let mut packages: Vec<(&Package, &[u8])> = extra_packages.to_vec();
    packages.extend(loaded.iter().map(|(p, d)| (p, d.as_slice())));
    resolve_slot_textures(closure, pkg, data, &packages);

    // UT99 player classes name their skin instead (`DefaultSkinName`,
    // e.g. "SoldierSkins.blkt"); the game script picks `<skin><n>` per slot.
    if let Some((skin_package, base)) = skins
        .as_ref()
        .and_then(|s| s.default_skin_name.as_deref())
        .and_then(|n| n.split_once('.'))
    {
        if closure.textures.iter().any(Option::is_none) {
            let mut search = crate::convert::map::PackageSearch::new(search_dirs.to_vec());
            let found = extra_packages
                .iter()
                .find(|(p, _)| {
                    p.exports
                        .iter()
                        .any(|e| e.object_name.eq_ignore_ascii_case(&format!("{base}1")))
                })
                .map(|(p, d)| ((*p).clone(), d.to_vec()))
                .or_else(|| search.take(skin_package));
            if let Some((skin_pkg, skin_data)) = found {
                let class = skins.as_ref().map(|s| s.class.clone()).unwrap_or_default();
                apply_default_skin(closure, &skin_pkg, &skin_data, base, &class);
            }
        }
    }
}

/// Fill unresolved slots from a UT99 player skin: slot with skin index `i`
/// draws `<base><i + k>` (`Blkt1`..), or the first texture whose name starts
/// with it (face textures such as `blkt4Malcom`). `k` (0 or 1) is whichever
/// numbering resolves more slots.
fn apply_default_skin(
    closure: &mut CharacterClosure,
    skin_pkg: &Package,
    skin_data: &[u8],
    base: &str,
    class: &str,
) {
    let find = |name: &str| {
        let is_texture = |e: &&crate::package::ExportEntry| {
            crate::assets::common::export_class_name(skin_pkg, e) == "Texture"
        };
        skin_pkg
            .exports
            .iter()
            .position(|e| e.object_name.eq_ignore_ascii_case(name) && is_texture(&e))
            .or_else(|| {
                let lower = name.to_ascii_lowercase();
                skin_pkg.exports.iter().position(|e| {
                    e.object_name.to_ascii_lowercase().starts_with(&lower)
                        && e.object_name[lower.len()..]
                            .starts_with(|c: char| c.is_ascii_uppercase())
                        && is_texture(&e)
                })
            })
    };
    let slots: Vec<(usize, i32, u32)> = closure
        .character
        .mesh
        .materials
        .iter()
        .enumerate()
        .filter(|(i, _)| closure.textures.get(*i).is_some_and(Option::is_none))
        .map(|(i, m)| (i, m.skin_index, m.poly_flags))
        .collect();
    let hits = |k: i32| {
        slots
            .iter()
            .filter(|(_, s, _)| find(&format!("{base}{}", s + k)).is_some())
            .count()
    };
    let k = if hits(1) > hits(0) { 1 } else { 0 };
    let mut resolved = 0;
    for (i, skin_index, flags) in slots {
        let name = format!("{base}{}", skin_index + k);
        let Some(index) = find(&name) else { continue };
        let Ok(texture) = crate::assets::read_texture(skin_data, skin_pkg, index) else {
            continue;
        };
        closure.materials[i] = Some(translate_legacy_to_pbr(
            &texture.name.clone(),
            Some(texture.clone()),
            None,
            None,
            flags,
            false,
        ));
        if let Some(entry) = closure.manifest.entries.get_mut(i + 1) {
            entry.source_name = texture.name.clone();
            entry.target_name = Some(texture.name.clone());
            entry.status = "resolved".into();
        }
        closure.textures[i] = Some(texture);
        resolved += 1;
    }
    if resolved > 0 {
        closure.report.preserve(format!(
            "{resolved} slot(s) skinned from {class} DefaultSkinName {base}"
        ));
    }
}

/// Skin overrides from the defaults of the first class in `pkg` whose
/// `Mesh` default is export `mesh_index`.
struct ClassSkins {
    class: String,
    /// `MultiSkins[0..8]`.
    multi: Vec<Option<ObjectRef>>,
    skin: Option<ObjectRef>,
    /// UT99 `DefaultSkinName` ("SoldierSkins.blkt").
    default_skin_name: Option<String>,
}

fn class_skins(pkg: &Package, data: &[u8], mesh_index: usize) -> Option<ClassSkins> {
    let mesh_ref = ObjectRef::Export(mesh_index as u32);
    pkg.exports
        .iter()
        .filter(|e| e.class.is_null() && e.object_name != "None")
        .find_map(|e| {
            let props = crate::assets::level::read_class_defaults(pkg, e, data)?;
            let mesh = props.iter().find(|p| p.name == "Mesh")?.as_object()?;
            if mesh != mesh_ref {
                return None;
            }
            let mut multi = vec![None; 8];
            let mut skin = None;
            let mut default_skin_name = None;
            for p in &props {
                let r = p.as_object().filter(|o| !o.is_null());
                match p.name.as_str() {
                    "MultiSkins" if (p.array_index as usize) < 8 => {
                        multi[p.array_index as usize] = r
                    }
                    "Skin" => skin = r,
                    "DefaultSkinName" if p.type_id == 13 => {
                        default_skin_name = ue_string(pkg, &p.value)
                    }
                    _ => {}
                }
            }
            let any =
                multi.iter().any(Option::is_some) || skin.is_some() || default_skin_name.is_some();
            any.then(|| ClassSkins {
                class: e.object_name.clone(),
                multi,
                skin,
                default_skin_name,
            })
        })
}

/// A UE1/UE2 string property value (compact length, bytes, NUL).
fn ue_string(pkg: &Package, value: &[u8]) -> Option<String> {
    let mut r = crate::assets::common::PkgReader::new(value, pkg);
    let len = usize::try_from(r.read_compact_index().ok()?).ok()?;
    let start = r.pos() as usize;
    let bytes = value.get(start..start + len.checked_sub(1)?)?;
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// The outermost package name of import `index`.
fn top_package(pkg: &Package, index: u32) -> Option<String> {
    let mut import = pkg.imports.get(index as usize)?;
    while let ObjectRef::Import(i) = import.outer {
        import = pkg.imports.get(i as usize)?;
    }
    Some(import.object_name.clone())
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
        let mut tex_name = object_name(pkg, ObjectRef::from_raw(slot.texture_ref));
        let mut resolved = resolve_texture(&tex_name, pkg, data, skin_packages);
        // UC2 meshes keep no skin reference (the character class assigns it),
        // so try the skin package's `<Mesh>_Diffuse` / `<Mesh>` texture.
        if resolved.is_none() && slot.texture_ref == 0 && i == 0 {
            let mesh = closure.character.mesh.name.clone();
            for candidate in [format!("{mesh}_Diffuse"), mesh] {
                if let Some(t) = resolve_texture(&candidate, pkg, data, skin_packages) {
                    closure
                        .report
                        .defaulted(format!("skin {} matched by mesh name", t.name));
                    tex_name = t.name.clone();
                    resolved = Some(t);
                    break;
                }
            }
        }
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
    let packages = std::iter::once((pkg, data)).chain(extra.iter().copied());
    for (p, bytes) in packages {
        if let Ok(t) = p.texture_by_name(name, bytes) {
            return Some(t);
        }
        // A ScriptedTexture (UT99 ammo counters) is drawn at run time over its
        // SourceTexture; export that background.
        if let Some(source) = scripted_source(p, bytes, name) {
            if let Ok(t) = p.texture_by_name(&source, bytes) {
                return Some(t);
            }
        }
    }
    None
}

/// The `SourceTexture` of the `ScriptedTexture` export `name`, if it is one.
fn scripted_source(pkg: &Package, data: &[u8], name: &str) -> Option<String> {
    use crate::assets::common::{export_reader, read_property_list_ue12, skip_state_frame};
    let export = pkg.exports.iter().find(|e| {
        e.object_name.eq_ignore_ascii_case(name) && export_class_name(pkg, e) == "ScriptedTexture"
    })?;
    let mut r = export_reader(pkg, export, data).ok()?;
    skip_state_frame(&mut r, export).ok()?;
    let props = read_property_list_ue12(&mut r, pkg).ok()?;
    let source = props
        .iter()
        .find(|p| p.name == "SourceTexture")?
        .as_object()
        .filter(|o| !o.is_null())?;
    Some(object_name(pkg, source))
}
