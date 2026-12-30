// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Character closure loading (Phase A/B).

use crate::assets::common::export_class_name;
use crate::assets::common::object_name;
use crate::assets::ue2::material::Ue2PackageResolver;
use crate::assets::{ue1, ue2, ue3};
use crate::error::{ParseError, Result};
use crate::ir::closure::{CharacterClosure, CharacterSource, ClosureManifestEntry};
use crate::ir::fidelity::{FidelityReport, FidelitySeverity};
use crate::ir::material::{translate_legacy_to_pbr, IrMaterial};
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
    load_ue2_closure_at(source, pkg, data, mesh_name, None, skin_packages)
}

/// Like [`load_ue2_closure`], preferring `export_index` when duplicate names exist.
pub fn load_ue2_closure_at(
    source: CharacterSource,
    pkg: &Package,
    data: &[u8],
    mesh_name: Option<&str>,
    export_index: Option<usize>,
    skin_packages: &[(&Package, &[u8])],
) -> Result<CharacterClosure> {
    // Early UE3 (v180..=194) has UE2 package tables but UE3 objects.
    if pkg.header.is_early_ue3_proto() {
        return load_ue3_closure_at(source, pkg, data, mesh_name, export_index);
    }
    let (character, animation) = ue2::read_character_mesh_at(pkg, data, mesh_name, export_index)?;
    let mut closure = CharacterClosure::new(source, character);

    closure.manifest.entries.push(ClosureManifestEntry {
        source_name: closure.character.name.clone(),
        source_class: "SkeletalMesh".into(),
        required: true,
        target_name: Some(closure.character.name.clone()),
        status: "resolved".into(),
    });

    if let Some(export) = animation {
        match ue2::parse_animations_reporting(
            pkg,
            export,
            data,
            &closure.character.skeleton,
            &mut closure.report,
        ) {
            Ok(sequences) => {
                if let Some(first) = sequences.first() {
                    closure.manifest.entries.push(ClosureManifestEntry {
                        source_name: first.name.clone(),
                        source_class: "MeshAnimation".into(),
                        required: true,
                        target_name: None,
                        status: "resolved".into(),
                    });
                }
                closure.character.animations = sequences;
            }
            Err(ParseError::Uc2ExternalAnimation) => {
                note_skipped_xpr_animation(&mut closure.report, &export.object_name, None);
            }
            Err(ParseError::Uc2ExternalAnimationUnreadable(reason)) => {
                note_skipped_xpr_animation(&mut closure.report, &export.object_name, Some(&reason));
            }
            Err(err) => return Err(err),
        }
    }

    resolve_slot_textures(&mut closure, pkg, data, skin_packages);
    Ok(closure)
}

pub(crate) fn note_skipped_xpr_animation(
    report: &mut FidelityReport,
    name: &str,
    reason: Option<&str>,
) {
    let message = match reason {
        Some(reason) => {
            format!("Skipped {name}: Xbox .xpr animation could not be read ({reason})")
        }
        None => format!("Skipped {name}: animation keys are stored in an Xbox .xpr file"),
    };
    report.loss(FidelitySeverity::Lossy, "animation", message);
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
    if !missing.is_empty() {
        let refs: Vec<(i32, u32)> = missing
            .iter()
            .map(|&i| {
                let m = &closure.character.mesh.materials[i];
                (m.texture_ref, m.poly_flags)
            })
            .collect();
        let mut search = crate::convert::map::PackageSearch::new(search_dirs.to_vec());
        let found = crate::convert::map::resolve_ue2_material_refs(pkg, data, &refs, &mut search);
        for (&i, resolved) in missing.iter().zip(found) {
            let Some(mut res) = resolved else { continue };
            if res.diffuse.is_some() {
                if closure.emissive_textures.len() <= i {
                    closure.emissive_textures.resize(i + 1, None);
                }
                if closure.reflections.len() <= i {
                    closure.reflections.resize(i + 1, None);
                }
                closure.emissive_textures[i] = res.emissive.take();
                closure.reflections[i] = res.reflection.take();
            }
            let Some(texture) = res.diffuse.take().or(res.emissive.take()) else {
                continue;
            };
            let slot = &closure.character.mesh.materials[i];
            closure.materials[i] = Some(res.material);
            let entry = ClosureManifestEntry {
                source_name: object_name(pkg, ObjectRef::from_raw(slot.texture_ref)),
                source_class: res.shader_class,
                required: false,
                target_name: Some(texture.name.clone()),
                status: "resolved".into(),
            };
            // The slot's first pass logged it unresolved: replace that line so
            // the report doesn't count the slot both ways.
            match closure
                .manifest
                .entries
                .iter_mut()
                .find(|e| e.status == "unresolved" && e.source_name == entry.source_name)
            {
                Some(old) => *old = entry,
                None => closure.manifest.entries.push(entry),
            }
            closure.textures[i] = Some(texture);
        }
    }

    // If the mesh links an external MeshAnimation (e.g. `#exec MESH DEFAULTANIM
    // ANIM=HumanMaleA.BipedMaleA`), resolve it from `search_dirs` so renders
    // and viewer previews can play its animations automatically.
    if closure.character.animations.is_empty() {
        if let Some(ref ext) = closure.character.external_animation {
            if let Some((anim_pkg, anim_name)) = ext.split_once('.') {
                let mut search = crate::convert::map::PackageSearch::new(search_dirs.to_vec());
                if let Some((apkg, adata)) = search.get(anim_pkg) {
                    let dropped = closure.report.dropped.len();
                    match ue2::read_animation_set_reporting(
                        apkg,
                        adata,
                        anim_name,
                        &closure.character.skeleton,
                        &mut closure.report,
                    ) {
                        Ok(sequences) => closure.character.animations = sequences,
                        Err(ParseError::Uc2ExternalAnimation) => {
                            note_skipped_xpr_animation(&mut closure.report, ext, None);
                        }
                        Err(ParseError::Uc2ExternalAnimationUnreadable(reason)) => {
                            note_skipped_xpr_animation(&mut closure.report, ext, Some(&reason));
                        }
                        Err(err) if closure.report.dropped.len() == dropped => {
                            closure.report.loss(
                                FidelitySeverity::Lossy,
                                "animation",
                                format!("Skipped {ext}: {err}"),
                            );
                        }
                        // If every clip was ambiguous, each already has a warning.
                        Err(_) => {}
                    }
                }
            }
        }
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
    load_ue3_closure_at(source, pkg, data, mesh_name, None)
}

/// Like [`load_ue3_closure`], preferring `export_index` when duplicate names exist.
pub fn load_ue3_closure_at(
    source: CharacterSource,
    pkg: &Package,
    data: &[u8],
    mesh_name: Option<&str>,
    export_index: Option<usize>,
) -> Result<CharacterClosure> {
    let fits = |e: &crate::package::ExportEntry| {
        export_class_name(pkg, e).eq_ignore_ascii_case("SkeletalMesh")
            && mesh_name.is_none_or(|n| e.object_name.eq_ignore_ascii_case(n))
    };
    let export = export_index
        .and_then(|i| pkg.exports.get(i))
        .filter(|e| fits(e))
        .or_else(|| pkg.exports.iter().find(|e| fits(e)))
        .ok_or_else(|| crate::error::ParseError::MissingExport {
            name: mesh_name.unwrap_or("SkeletalMesh").into(),
        })?;
    let mut mesh = ue3::read_skeletal_mesh_export(pkg, export, data)?;
    inherit_body_placement(pkg, data, export, &mut mesh);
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
            !bones.is_empty()
                && (bones.iter().all(|b| skeleton.bone_index(b).is_some())
                    // An early UE3 AnimSet can animate 3 finger bones the mesh
                    // lacks; those tracks are dropped, the rest still fit.
                    || (pkg.header.is_early_ue3_proto()
                        && skeleton.bone_index(&bones[0]) == Some(0)))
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
    let turned = super::rest_pose::align_rest_pose_to_animations(&mut closure.character);
    if !turned.is_empty() {
        closure.report.preserve(format!(
            "reference pose turned to stand like the animations: {}",
            turned.join(", ")
        ));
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

    // Slots hold material references; extract UE3 Material / MIC metadata and
    // resolve textures (preserving original material refs for cross-package search).
    let orig_refs: Vec<i32> = closure
        .character
        .mesh
        .materials
        .iter()
        .map(|s| s.texture_ref)
        .collect();
    closure.normal_textures = orig_refs
        .iter()
        .map(|&mat_ref| {
            let normal = ue3::material::normal_texture(pkg, data, mat_ref)?;
            ue3_normal_map(pkg, data, normal)
        })
        .collect();

    let slot_count = orig_refs.len();
    closure.textures = Vec::with_capacity(slot_count);
    closure.materials = Vec::with_capacity(slot_count);
    closure.emissive_textures = vec![None; slot_count];
    for (i, &mat_ref) in orig_refs.iter().enumerate() {
        let mat_name = object_name(pkg, ObjectRef::from_raw(mat_ref));
        let info = ue3::material::read_material_info(pkg, data, mat_ref);
        let diff_ref = info
            .as_ref()
            .and_then(|m| m.diffuse_ref.or(m.emissive_ref))
            .or_else(|| ue3::material::diffuse_texture(pkg, data, mat_ref));
        let diff_name = diff_ref.map(|r| object_name(pkg, ObjectRef::from_raw(r)));
        let mut resolved = diff_ref.and_then(|r| ue3_local_texture(pkg, data, r));
        if let Some(m) = info.as_ref() {
            if matches!(
                m.blend_mode,
                crate::ir::material::BlendMode::Masked
                    | crate::ir::material::BlendMode::Translucent
            ) {
                if let Some(op_ref) = m.opacity_ref {
                    if diff_ref != Some(op_ref) {
                        if let Some(op_tex) = ue3_local_texture(pkg, data, op_ref) {
                            if let Some(comp) = ue2::material::composite_opacity(
                                resolved.as_ref(),
                                &op_tex,
                                &m.name,
                            ) {
                                resolved = Some(comp);
                            }
                        }
                    }
                }
            }
        }

        let label = diff_name.unwrap_or_else(|| mat_name.clone());
        closure.manifest.entries.push(ClosureManifestEntry {
            source_name: label.clone(),
            source_class: "Material".into(),
            required: false,
            target_name: resolved.as_ref().map(|t| t.name.clone()),
            status: if resolved.is_some() {
                "resolved"
            } else {
                "unresolved"
            }
            .into(),
        });
        let norm_tex = closure
            .normal_textures
            .get(i)
            .and_then(|n| n.as_ref())
            .cloned();
        let mut material = translate_legacy_to_pbr(
            &format!("slot_{i}_{mat_name}"),
            resolved.clone(),
            norm_tex,
            None,
            0,
            info.as_ref().is_some_and(|m| m.two_sided),
        );
        if let Some(m) = info {
            closure.emissive_textures[i] =
                apply_ue3_local_material(&mut material, &m, diff_ref, resolved.is_some(), |r| {
                    ue3_local_texture(pkg, data, r)
                });
        }
        closure.materials.push(Some(material));
        closure.textures.push(resolved);
    }
    Ok(closure)
}

fn apply_ue3_local_material(
    material: &mut IrMaterial,
    info: &ue3::material::Ue3MaterialInfo,
    diffuse_ref: Option<i32>,
    has_base_image: bool,
    decode_texture: impl FnOnce(i32) -> Option<IrTexture>,
) -> Option<IrTexture> {
    material.blend_mode = info.blend_mode;
    material.opacity_mask = info.blend_mode == crate::ir::material::BlendMode::Masked;
    material.alpha_cutoff = info.alpha_cutoff;
    material.unlit = info.unlit;
    if info.unlit && has_base_image && info.emissive_ref.is_some_and(|r| Some(r) == diffuse_ref) {
        if let Some(tint) = info.emissive_color {
            material.base_color_tint[..3].copy_from_slice(&tint);
        }
    }

    let glow = info
        .diffuse_ref
        .and(info.emissive_ref)
        .filter(|&r| Some(r) != diffuse_ref)
        .and_then(decode_texture)
        .and_then(|texture| texture.ue3_glow(info.emissive_color.is_some()))?;
    material.emissive_map = Some(glow.name.clone());
    let [r, g, b] = info.emissive_color.unwrap_or([1.0; 3]);
    material.emissive_color = [r, g, b, 1.0];
    Some(glow)
}

/// An early UE3 attachment mesh on the body's skeleton (a separate head)
/// stores no `RotOrigin` of its own: the engine draws it as a child of the
/// body component, so it stands up through the body's. Take the placement of
/// a mesh in the same package that has the same bones.
fn inherit_body_placement(
    pkg: &Package,
    data: &[u8],
    export: &crate::package::ExportEntry,
    mesh: &mut crate::ir::IrSkeletalMesh,
) {
    if !pkg.header.is_early_ue3_proto()
        || mesh
            .legacy_placement
            .is_none_or(|p| p.upright_rotator().is_some())
    {
        return;
    }
    let same_bones = |other: &crate::ir::IrSkeletalMesh| {
        let (a, b) = (&mesh.skeleton.bones, &other.skeleton.bones);
        a.len() > 1
            && a.len() == b.len()
            && a.iter()
                .zip(b)
                .all(|(x, y)| x.name.eq_ignore_ascii_case(&y.name))
    };
    let body = pkg
        .exports
        .iter()
        .filter(|e| {
            !std::ptr::eq(*e, export)
                && export_class_name(pkg, e).eq_ignore_ascii_case("SkeletalMesh")
        })
        .filter_map(|e| ue3::read_skeletal_mesh_export(pkg, e, data).ok())
        .find(|m| {
            same_bones(m)
                && m.legacy_placement
                    .is_some_and(|p| p.upright_rotator().is_some())
        });
    if let Some(body) = body {
        mesh.legacy_placement = body.legacy_placement;
    }
}

// Import names can coincide with unrelated exports in this package. Leave
// them for resolve_ue3_slots_from_search, which knows their owning package.
fn ue3_local_texture(pkg: &Package, data: &[u8], raw: i32) -> Option<IrTexture> {
    let ObjectRef::Export(index) = ObjectRef::from_raw(raw) else {
        return None;
    };
    crate::assets::read_texture(data, pkg, index as usize).ok()
}

fn ue3_normal_map(pkg: &Package, data: &[u8], normal: i32) -> Option<IrTexture> {
    ue3_local_texture(pkg, data, normal)?.to_gltf_normal()
}

/// Fill any UE3 skeletal mesh material/texture slots left unresolved (or
/// inheriting from cross-package `Parent` materials / streamed `.tfc` mips)
/// using packages found in `search_dirs`.
pub fn resolve_ue3_slots_from_search(
    closure: &mut CharacterClosure,
    pkg: &Package,
    data: &[u8],
    search_dirs: &[std::path::PathBuf],
) {
    let mut search = crate::convert::map::PackageSearch::new(search_dirs.to_vec());
    let orig_refs: Vec<i32> = closure
        .character
        .mesh
        .materials
        .iter()
        .map(|s| s.texture_ref)
        .collect();
    for (i, &mat_ref) in orig_refs.iter().enumerate() {
        if mat_ref == 0 {
            continue;
        }
        let orig_name = object_name(pkg, ObjectRef::from_raw(mat_ref));
        let res = crate::convert::map::resolve_ue3_material_in(
            None,
            ObjectRef::from_raw(mat_ref),
            (pkg, data),
            &mut search,
        );
        if let Some(norm) = res.normal {
            if i < closure.normal_textures.len() && closure.normal_textures[i].is_none() {
                closure.normal_textures[i] = norm.to_gltf_normal();
            }
        }
        if closure.emissive_textures.len() < closure.materials.len() {
            closure
                .emissive_textures
                .resize(closure.materials.len(), None);
        }
        if let Some(glow) = res.emissive {
            if i < closure.emissive_textures.len() && closure.emissive_textures[i].is_none() {
                closure.emissive_textures[i] = Some(glow);
            }
        }
        let had_glow = closure
            .emissive_textures
            .get(i)
            .and_then(Option::as_ref)
            .map(|g| g.name.clone());
        let mut mat = res.material;
        mat.name = format!("slot_{i}_{}", mat.name);
        if res.diffuse.is_none() && closure.textures.get(i).and_then(Option::as_ref).is_some() {
            // Keep locally decoded texture when search did not override it,
            // while still applying inherited blend/two-sided/cutoff/unlit flags.
            if let Some(local_tex) = closure.textures[i].as_ref() {
                mat.base_color_map = Some(local_tex.name.clone());
            }
        } else if let Some(tex) = res.diffuse {
            let entry = ClosureManifestEntry {
                source_name: res.tex_label.clone().unwrap_or_else(|| orig_name.clone()),
                source_class: "Material".into(),
                required: false,
                target_name: Some(tex.name.clone()),
                status: "resolved".into(),
            };
            match closure.manifest.entries.iter_mut().find(|e| {
                e.status == "unresolved"
                    && e.source_class == "Material"
                    && (e.source_name == entry.source_name || e.source_name == orig_name)
            }) {
                Some(old) => {
                    old.source_name = entry.source_name;
                    old.target_name = entry.target_name;
                    old.status = entry.status;
                }
                None => {
                    // Only append if there wasn't already a matching resolved entry.
                    if !closure.manifest.entries.iter().any(|e| {
                        e.status == "resolved"
                            && e.source_class == "Material"
                            && e.target_name.as_deref() == Some(tex.name.as_str())
                    }) {
                        closure.manifest.entries.push(entry);
                    }
                }
            }
            closure.textures[i] = Some(tex);
        }
        if mat.emissive_map.is_none() && had_glow.is_some() {
            mat.emissive_map = had_glow;
            if let Some(Some(local)) = closure.materials.get(i) {
                mat.emissive_color = local.emissive_color;
            }
        }
        closure.materials[i] = Some(mat);
    }
}

/// Load a named UE4/UE5 `SkeletalMesh` (first one when `mesh_name` is `None`)
/// from an already-opened [`crate::archive::LoadedPackage`], resolving its
/// materials and textures via `load_pkg`.
pub fn load_ue45_closure_from_loaded<F>(
    source: CharacterSource,
    lp: &crate::archive::LoadedPackage,
    mesh_name: Option<&str>,
    load_pkg: F,
) -> Result<CharacterClosure>
where
    F: FnMut(&str) -> Result<crate::archive::LoadedPackage>,
{
    load_ue45_closure_from_loaded_at(source, lp, mesh_name, None, load_pkg)
}

/// Like [`load_ue45_closure_from_loaded`], preferring `export_index` when duplicate names exist.
pub fn load_ue45_closure_from_loaded_at<F>(
    source: CharacterSource,
    lp: &crate::archive::LoadedPackage,
    mesh_name: Option<&str>,
    export_index: Option<usize>,
    mut load_pkg: F,
) -> Result<CharacterClosure>
where
    F: FnMut(&str) -> Result<crate::archive::LoadedPackage>,
{
    let fits = |e: &crate::package::ExportEntry| {
        export_class_name(&lp.package, e).eq_ignore_ascii_case("SkeletalMesh")
            && mesh_name.is_none_or(|n| e.object_name.eq_ignore_ascii_case(n))
    };
    let export = export_index
        .and_then(|i| lp.package.exports.get(i))
        .filter(|e| fits(e))
        .or_else(|| lp.package.exports.iter().find(|e| fits(e)))
        .ok_or_else(|| crate::error::ParseError::MissingExport {
            name: mesh_name.unwrap_or("SkeletalMesh").into(),
        })?;
    let mesh = crate::assets::ue45::skeletal_mesh::read_skeletal_mesh(
        &lp.package,
        export,
        &lp.data,
        lp.bulk.as_deref(),
    )?;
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

    let mut cache = crate::assets::ue45::material::MaterialCache::default();
    let res = crate::assets::ue45::material::resolve_mesh_materials_cached(
        lp,
        &closure.character.mesh,
        &mut cache,
        &mut load_pkg,
    );
    let slots = closure
        .character
        .mesh
        .materials
        .len()
        .max(res.materials.len());
    closure.materials = vec![None; slots];
    closure.textures = vec![None; slots];
    closure.normal_textures = vec![None; slots];
    closure.emissive_textures = vec![None; slots];
    for (i, (((mat, dtex), ntex), etex)) in res
        .materials
        .into_iter()
        .zip(res.diffuse_textures)
        .zip(res.normal_textures)
        .zip(res.emissive_textures)
        .enumerate()
    {
        let status = if dtex.is_some() {
            "resolved"
        } else {
            "material-only"
        };
        closure.manifest.entries.push(ClosureManifestEntry {
            source_name: mat.name.clone(),
            source_class: "Material".into(),
            required: false,
            target_name: mat.base_color_map.clone(),
            status: status.into(),
        });
        closure.materials[i] = Some(mat);
        closure.textures[i] = dtex;
        closure.normal_textures[i] = ntex;
        closure.emissive_textures[i] = etex;
    }
    Ok(closure)
}

fn validate_content_rel(rel: &str) -> Result<std::path::PathBuf> {
    if rel.is_empty() || rel.contains('\\') {
        return Err(crate::error::ParseError::Unsupported(format!(
            "unsafe relative package path: {rel}"
        )));
    }
    let mut out = std::path::PathBuf::new();
    for c in std::path::Path::new(rel).components() {
        match c {
            std::path::Component::Normal(s) => out.push(s),
            _ => {
                return Err(crate::error::ParseError::Unsupported(format!(
                    "unsafe relative package path: {rel}"
                )));
            }
        }
    }
    Ok(out)
}

fn find_case_insensitive(
    base: &std::path::Path,
    rel: &std::path::Path,
) -> Option<std::path::PathBuf> {
    if base.join(rel).is_file() {
        return Some(base.join(rel));
    }
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        let want = comp.as_os_str().to_str()?;
        let entries = std::fs::read_dir(&cur).ok()?;
        let hit = entries.flatten().find(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(want))
        })?;
        cur = hit.path();
    }
    cur.is_file().then_some(cur)
}

fn open_with_package_ext(
    base: &std::path::Path,
    rel: &std::path::Path,
) -> Option<crate::archive::LoadedPackage> {
    let exact = base.join(rel);
    if let Some(found) = find_case_insensitive(base, rel) {
        if let Ok(lp) = crate::archive::LoadedPackage::open(&found) {
            return Some(lp);
        }
    }
    let _ = exact;
    for ext in [".uasset", ".umap"] {
        let mut with_ext = rel.as_os_str().to_os_string();
        with_ext.push(ext);
        if let Some(found) = find_case_insensitive(base, std::path::Path::new(&with_ext)) {
            if let Ok(lp) = crate::archive::LoadedPackage::open(&found) {
                return Some(lp);
            }
        }
    }
    None
}

/// Resolves a cooked `/Game/...` or `/Engine/...` package reference relative to
/// an ancestor `Content/` directory on disk, validating every path component and
/// appending `.uasset`/`.umap` without corrupting stems containing dots.
pub fn open_relative_content_package(
    content_root: Option<&std::path::Path>,
    pkg_path: &str,
) -> Result<crate::archive::LoadedPackage> {
    let Some(root) = content_root else {
        return Err(crate::error::ParseError::Unsupported(format!(
            "cannot resolve {pkg_path} without a Content folder"
        )));
    };
    let lower = pkg_path.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("/game/") {
        let orig_rel = &pkg_path["/game/".len()..];
        let sub = validate_content_rel(orig_rel)?;
        let _ = rest;
        if let Some(lp) = open_with_package_ext(root, &sub) {
            return Ok(lp);
        }
        let mut fallback = root.join(&sub);
        let mut os = fallback.as_os_str().to_os_string();
        os.push(".uasset");
        fallback = std::path::PathBuf::from(os);
        return crate::archive::LoadedPackage::open(&fallback);
    }
    if lower.starts_with("/engine/") {
        let orig_rel = &pkg_path["/engine/".len()..];
        let sub = validate_content_rel(orig_rel)?;
        if let Some(proj) = root.parent() {
            for base in [
                proj.join("Engine/Content"),
                proj.parent()
                    .map(|g| g.join("Engine/Content"))
                    .unwrap_or_default(),
            ] {
                if !base.as_os_str().is_empty() {
                    if let Some(lp) = open_with_package_ext(&base, &sub) {
                        return Ok(lp);
                    }
                }
            }
        }
    }
    Err(crate::error::ParseError::Unsupported(format!(
        "cannot resolve external package {pkg_path} without --game"
    )))
}

/// How many animations a loose UE4/UE5 mesh picks up by itself (a project
/// can hold hundreds for one skeleton; the rest load by name).
pub const UE45_AUTO_ANIMATIONS: usize = 8;

/// `AnimSequence`s under a loose `Content` folder that target the skeleton of
/// the mesh in `mesh_pkg`: the first `limit` by path (all of them when `only`
/// names one). Also returns how many the folder holds for that skeleton.
pub fn load_ue45_content_animations(
    mesh_pkg: &crate::archive::LoadedPackage,
    mesh_name: Option<&str>,
    content_root: &std::path::Path,
    skeleton: &crate::ir::IrSkeleton,
    only: Option<&str>,
    limit: usize,
) -> (Vec<crate::ir::IrAnimSequence>, usize) {
    use crate::assets::ue45::{anim, skeleton::read_skeleton};
    let class_export = |lp: &crate::archive::LoadedPackage, class: &str, name: Option<&str>| {
        lp.package.exports.iter().position(|e| {
            export_class_name(&lp.package, e).eq_ignore_ascii_case(class)
                && name.is_none_or(|n| e.object_name.eq_ignore_ascii_case(n))
        })
    };
    let Some(skel_path) = class_export(mesh_pkg, "SkeletalMesh", mesh_name).and_then(|i| {
        anim::mesh_skeleton_path(
            &mesh_pkg.package,
            &mesh_pkg.package.exports[i],
            &mesh_pkg.data,
        )
        .ok()
        .flatten()
    }) else {
        return (Vec::new(), 0);
    };
    let mut hits = anim::find_anim_packages(content_root, &skel_path);
    let found = hits.len();
    if let Some(name) = only {
        hits.retain(|p| {
            p.file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(name))
        });
    }
    // Track indices refer to the Skeleton asset's bones, which can differ
    // from the mesh's own.
    let source_skeleton = open_relative_content_package(Some(content_root), &skel_path)
        .ok()
        .and_then(|sp| {
            let i = class_export(&sp, "Skeleton", None)?;
            read_skeleton(&sp.package, &sp.package.exports[i], &sp.data).ok()
        });
    let mut acl_db_cache: std::collections::HashMap<
        String,
        std::sync::Arc<crate::assets::ue45::acl::AclDatabase>,
    > = std::collections::HashMap::new();
    let mut out = Vec::new();
    for path in hits {
        if out.len() >= limit {
            break;
        }
        let Ok(lp) = crate::archive::LoadedPackage::open(&path) else {
            continue;
        };
        let Some(i) = class_export(&lp, "AnimSequence", None) else {
            continue;
        };
        let export = &lp.package.exports[i];
        let same = anim::anim_skeleton_path(&lp.package, export, &lp.data)
            .ok()
            .flatten()
            .is_some_and(|p| p.eq_ignore_ascii_case(&skel_path));
        if !same {
            continue;
        }
        let anim_dir = path.parent();
        match anim::read_anim_sequence_with_db_cache(
            &lp.package,
            export,
            &lp.data,
            skeleton,
            source_skeleton.as_ref(),
            |pkg_path| {
                if let Ok(found) = open_relative_content_package(Some(content_root), pkg_path) {
                    return Ok(found);
                }
                if let (Some(dir), Some(leaf)) = (
                    anim_dir,
                    pkg_path.rsplit('/').next().filter(|s| !s.is_empty()),
                ) {
                    if let Some(found) = open_with_package_ext(dir, std::path::Path::new(leaf)) {
                        return Ok(found);
                    }
                }
                open_relative_content_package(Some(content_root), pkg_path)
            },
            &mut acl_db_cache,
        ) {
            Ok(seq) if !seq.tracks.is_empty() => out.push(seq),
            _ => {}
        }
    }
    (out, found)
}

/// Load a named UE4/UE5 `SkeletalMesh` closure from a `.uasset` on disk,
/// resolving `/Game/...` material and texture references against an ancestor
/// `Content/` directory when one exists.
pub fn load_ue45_closure(
    source: CharacterSource,
    package_path: &std::path::Path,
    mesh_name: Option<&str>,
) -> Result<CharacterClosure> {
    load_ue45_closure_at(source, package_path, mesh_name, None)
}

/// Like [`load_ue45_closure`], preferring `export_index` when duplicate names exist.
pub fn load_ue45_closure_at(
    source: CharacterSource,
    package_path: &std::path::Path,
    mesh_name: Option<&str>,
    export_index: Option<usize>,
) -> Result<CharacterClosure> {
    let lp = crate::archive::LoadedPackage::open(package_path)?;
    let content_root = package_path.ancestors().find(|a| {
        a.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("content"))
    });
    let mut closure =
        load_ue45_closure_from_loaded_at(source, &lp, mesh_name, export_index, |pkg_path| {
            open_relative_content_package(content_root, pkg_path)
        })?;
    if let Some(root) = content_root {
        let (animations, _) = load_ue45_content_animations(
            &lp,
            mesh_name,
            root,
            &closure.character.skeleton,
            None,
            UE45_AUTO_ANIMATIONS,
        );
        closure.character.animations = animations;
    }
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
                && (export_class_name(pkg, e).eq_ignore_ascii_case("SkeletalMesh")
                    || ue1::eca::is_mesh(pkg, e))
        })
        .ok_or_else(|| crate::error::ParseError::MissingExport {
            name: character.name.clone(),
        })?;
    let class = export_class_name(pkg, &pkg.exports[export_index]);
    let is_eca = class.eq_ignore_ascii_case(ue1::eca::MESH_CLASS);
    let mut closure = CharacterClosure::new(source, character);
    if is_eca {
        load_eca_animation(&mut closure, search_dirs);
    }
    closure.manifest.entries.push(ClosureManifestEntry {
        source_name: closure.character.name.clone(),
        source_class: class,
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
    if is_eca {
        apply_eca_skins(&mut closure, extra_packages, search_dirs);
    }
    Ok(closure)
}

/// An `ecaMesh` names its default `ecaAnim` in another package
/// (`XPlayerAnims_rc.BotAnimsA`): read it from `search_dirs`.
fn load_eca_animation(closure: &mut CharacterClosure, search_dirs: &[std::path::PathBuf]) {
    let Some((anim_pkg, anim_name)) = closure
        .character
        .external_animation
        .as_deref()
        .and_then(|e| e.split_once('.'))
    else {
        return;
    };
    let mut search = crate::convert::map::PackageSearch::new(search_dirs.to_vec());
    let Some((apkg, adata)) = search.get(anim_pkg) else {
        return;
    };
    if let Ok(seqs) =
        ue1::eca::read_animation_set(apkg, adata, anim_name, &closure.character.skeleton)
    {
        closure.character.animations = seqs;
    }
}

/// Skin unresolved `ecaMesh` slots from `PlayerSkins` by the player classes'
/// texture names (`<Name>BodyA`, `<Name>HeadA`).
fn apply_eca_skins(
    closure: &mut CharacterClosure,
    extra_packages: &[(&Package, &[u8])],
    search_dirs: &[std::path::PathBuf],
) {
    let missing: Vec<(usize, String)> = (0..closure.textures.len())
        .filter(|&i| closure.textures[i].is_none())
        .filter_map(|i| {
            let slot = closure.character.mesh.materials.get(i)?.skin_index;
            Some((
                i,
                ue1::eca::default_skin_name(&closure.character.name, slot)?,
            ))
        })
        .collect();
    if missing.is_empty() {
        return;
    }
    let mut search = crate::convert::map::PackageSearch::new(search_dirs.to_vec());
    let loaded = search.take("PlayerSkins");
    let mut packages: Vec<(&Package, &[u8])> = extra_packages.to_vec();
    packages.extend(loaded.iter().map(|a| (&a.0, a.1.as_slice())));
    let mut resolved = 0;
    for (i, name) in missing {
        let found = packages.iter().find_map(|(p, d)| {
            let index = p.exports.iter().position(|e| {
                e.object_name.eq_ignore_ascii_case(&name)
                    && export_class_name(p, e).eq_ignore_ascii_case("Texture")
            })?;
            crate::assets::read_texture(d, p, index).ok()
        });
        let Some(texture) = found else { continue };
        closure.materials[i] = Some(translate_legacy_to_pbr(
            &texture.name.clone(),
            Some(texture.clone()),
            None,
            None,
            0,
            false,
        ));
        // Slot entries are the manifest's last `textures.len()` lines.
        let line = closure.manifest.entries.len() + i - closure.textures.len();
        if let Some(entry) = closure.manifest.entries.get_mut(line) {
            entry.source_name = texture.name.clone();
            entry.target_name = Some(texture.name.clone());
            entry.status = "resolved".into();
        }
        closure.textures[i] = Some(texture);
        resolved += 1;
    }
    if resolved > 0 {
        closure.report.preserve(format!(
            "{resolved} slot(s) skinned from PlayerSkins by name"
        ));
    }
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
    let skins = class_skins(pkg, data, export_index);
    if let Some(skins) = &skins {
        let mut imported_skin = false;
        for slot in &mut closure.character.mesh.materials {
            let skin = usize::try_from(slot.skin_index)
                .ok()
                .and_then(|i| skins.multi.get(i).copied().flatten())
                .or_else(|| {
                    // A mesh's own texture stays, unless it is one that cannot
                    // be drawn here (fire, water): `Skin` stands in for it.
                    skins.skin.filter(|_| {
                        slot.skin_index == 0
                            || slot.texture_ref == 0
                            || is_procedural_texture(pkg, slot.texture_ref)
                    })
                });
            if let Some(r) = skin {
                slot.texture_ref = r.to_raw();
                imported_skin |= matches!(r, ObjectRef::Import(_));
            }
        }
        if imported_skin {
            closure
                .report
                .preserve(format!("skins from the {} class defaults", skins.class));
        }
    }
    // Class overrides and untouched mesh slots can import different packages.
    let mut wanted: Vec<_> = closure
        .character
        .mesh
        .materials
        .iter()
        .filter_map(|slot| match ObjectRef::from_raw(slot.texture_ref) {
            ObjectRef::Import(i) => top_package(pkg, i),
            _ => None,
        })
        .collect();
    wanted.sort();
    wanted.dedup();
    let mut search = crate::convert::map::PackageSearch::new(search_dirs.to_vec());
    let loaded: Vec<_> = wanted.iter().filter_map(|name| search.take(name)).collect();
    let mut packages: Vec<(&Package, &[u8])> = extra_packages.to_vec();
    packages.extend(loaded.iter().map(|l| (&l.0, l.1.as_slice())));
    resolve_slot_textures(closure, pkg, data, &packages);

    apply_script_skins(closure, pkg, data, &packages);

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
                .map(|(p, d)| std::sync::Arc::new(((*p).clone(), d.to_vec())))
                .or_else(|| search.take(skin_package));
            if let Some(found) = found {
                let (skin_pkg, skin_data) = &*found;
                let class = skins.as_ref().map(|s| s.class.clone()).unwrap_or_default();
                apply_default_skin(closure, skin_pkg, skin_data, base, &class);
            }
        }
    }

    // UT99 Bonus Pack meshes carry no skin defaults: `<mesh>skins.utx`.
    if closure.textures.iter().any(Option::is_none) {
        apply_mesh_skins_package(closure, search_dirs);
    }
}

/// Whether `texture_ref` is a texture the engine generates at run time
/// (`FireTexture`, `WetTexture`, ...).
fn is_procedural_texture(pkg: &Package, texture_ref: i32) -> bool {
    let class = match ObjectRef::from_raw(texture_ref) {
        ObjectRef::Export(i) => match pkg.exports.get(i as usize) {
            Some(e) => export_class_name(pkg, e),
            None => return false,
        },
        ObjectRef::Import(i) => match pkg.imports.get(i as usize) {
            Some(i) => i.class_name.clone(),
            None => return false,
        },
        ObjectRef::Null => return false,
    };
    [
        "FireTexture",
        "IceTexture",
        "WaveTexture",
        "WetTexture",
        "FluidTexture",
    ]
    .iter()
    .any(|c| class.eq_ignore_ascii_case(c))
}

/// Fill unresolved slots from the script of the class that imports this
/// mesh (`#exec MESH MODELIMPORT MESH=<mesh>` in its `ScriptText`): its
/// `MESHMAP SETTEXTURE` lines, then the skins it assigns in code
/// (`Skins[0] = Texture'BugSkin';`). Critters in package version 94 are
/// skinned only that way.
fn apply_script_skins(
    closure: &mut CharacterClosure,
    pkg: &Package,
    data: &[u8],
    packages: &[(&Package, &[u8])],
) {
    if closure.textures.iter().all(Option::is_some) {
        return;
    }
    let mesh = closure.character.mesh.name.clone();
    let found = pkg.exports.iter().find_map(|e| {
        if !e.object_name.eq_ignore_ascii_case("ScriptText")
            || !export_class_name(pkg, e).eq_ignore_ascii_case("TextBuffer")
        {
            return None;
        }
        let ObjectRef::Export(owner) = e.outer else {
            return None;
        };
        let start = usize::try_from(e.serial_offset).ok()?;
        let bytes = data.get(start..start.checked_add(usize::try_from(e.serial_size).ok()?)?)?;
        let text = crate::script::source::package_text_buffer(bytes, &pkg.header)?;
        let script = ue1::parse_import_script(&text);
        let sm = script
            .meshes
            .into_iter()
            .find(|m| m.name.eq_ignore_ascii_case(&mesh))?;
        let mut skins = sm.skins;
        skins.reverse(); // a later SETTEXTURE replaces an earlier one
        skins.extend(ue1::script_code_skins(&text));
        Some((pkg.exports.get(owner as usize)?.object_name.clone(), skins))
    });
    let Some((class, skins)) = found else {
        return;
    };
    let mut resolved = 0;
    for i in 0..closure.textures.len() {
        if closure.textures[i].is_some() {
            continue;
        }
        let slot = &closure.character.mesh.materials[i];
        let (skin_index, flags) = (slot.skin_index, slot.poly_flags);
        let Some(texture) = skins
            .iter()
            .find(|(n, _)| i64::from(*n) == i64::from(skin_index))
            .and_then(|(_, name)| resolve_texture(name, pkg, data, packages))
        else {
            continue;
        };
        // Slot entries are the manifest's last `textures.len()` lines.
        let line = closure.manifest.entries.len() + i - closure.textures.len();
        assign_slot_texture(closure, i, line, texture, flags);
        resolved += 1;
    }
    if resolved > 0 {
        closure.report.preserve(format!(
            "{resolved} slot(s) skinned from the {class} class script"
        ));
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
        let line = closure.manifest.entries.len() + i - closure.textures.len();
        assign_slot_texture(closure, i, line, texture, flags);
        resolved += 1;
    }
    if resolved > 0 {
        closure.report.preserve(format!(
            "{resolved} slot(s) skinned from {class} DefaultSkinName {base}"
        ));
    }
}

/// Record a resolved texture for material slot `i`; `line` is the slot's
/// manifest entry.
fn assign_slot_texture(
    closure: &mut CharacterClosure,
    i: usize,
    line: usize,
    texture: crate::ir::IrTexture,
    flags: u32,
) {
    closure.materials[i] = Some(translate_legacy_to_pbr(
        &texture.name.clone(),
        Some(texture.clone()),
        None,
        None,
        flags,
        false,
    ));
    if let Some(entry) = closure.manifest.entries.get_mut(line) {
        entry.source_name = texture.name.clone();
        entry.target_name = Some(texture.name.clone());
        entry.status = "resolved".into();
    }
    closure.textures[i] = Some(texture);
}

/// Match numbered skin textures (`T_cow_1`, `T_Nali_0`, `warr2`,
/// `warr3T_0`) to slots by skin index. Textures group into stems by their
/// slot digit; the stem (and 0/1 numbering offset) covering the most
/// distinct skin indices wins, ties broken alphabetically. Face, icon and
/// talk textures never count. Returns, per slot, an index into `names`.
fn match_numbered_skin(names: &[&str], skin_indices: &[i32]) -> Vec<Option<usize>> {
    // (lowercase stem, digit, name index)
    let mut parsed: Vec<(String, i32, usize)> = Vec::new();
    for (n, name) in names.iter().enumerate() {
        let lower = name.to_ascii_lowercase();
        if ["face", "icon", "talk"].iter().any(|w| lower.contains(w)) {
            continue;
        }
        let body = lower
            .strip_suffix("t_0")
            .filter(|b| b.ends_with(|c: char| c.is_ascii_digit()));
        let body = body.unwrap_or(&lower);
        let Some(last) = body.chars().last().filter(char::is_ascii_digit) else {
            continue;
        };
        let stem = &body[..body.len() - 1];
        if stem.is_empty() {
            continue;
        }
        parsed.push((stem.to_string(), last as i32 - '0' as i32, n));
    }
    let mut stems: Vec<&str> = parsed.iter().map(|(s, _, _)| s.as_str()).collect();
    stems.sort();
    stems.dedup();
    let pick = |stem: &str, digit: i32| {
        parsed
            .iter()
            .filter(|(s, d, _)| s == stem && *d == digit)
            .map(|(_, _, n)| *n)
            .min_by_key(|n| (names[*n].len(), names[*n].to_ascii_lowercase()))
    };
    let mut best: Option<(usize, &str, i32)> = None;
    for k in 0..=1 {
        for stem in &stems {
            let mut seen: Vec<i32> = skin_indices
                .iter()
                .copied()
                .filter(|s| pick(stem, s + k).is_some())
                .collect();
            seen.sort_unstable();
            seen.dedup();
            // Strictly better only: earlier stems and k = 0 win ties.
            if !seen.is_empty() && best.is_none_or(|(c, _, _)| seen.len() > c) {
                best = Some((seen.len(), stem, k));
            }
        }
    }
    skin_indices
        .iter()
        .map(|s| best.and_then(|(_, stem, k)| pick(stem, s + k)))
        .collect()
}

/// Find `<name>.utx` ignoring case (Linux file systems are case-sensitive).
fn find_utx_ci(search_dirs: &[std::path::PathBuf], stem: &str) -> Option<std::path::PathBuf> {
    search_dirs.iter().find_map(|dir| {
        std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find(|p| {
                p.is_file()
                    && p.file_stem()
                        .and_then(|s| s.to_str())
                        .is_some_and(|s| s.eq_ignore_ascii_case(stem))
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("utx"))
            })
    })
}

/// UT99 Bonus Pack meshes (`TCowMesh`, `tnalimesh`, `TSkM`) have no class
/// defaults; their skins sit in `<mesh>skins.utx`.
fn apply_mesh_skins_package(closure: &mut CharacterClosure, search_dirs: &[std::path::PathBuf]) {
    let mesh = closure.character.mesh.name.clone();
    let Some(path) = find_utx_ci(search_dirs, &format!("{mesh}skins")) else {
        return;
    };
    let Ok((skin_pkg, skin_data)) = Package::open(&path) else {
        return;
    };
    let tex: Vec<(usize, &str)> = skin_pkg
        .exports
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            crate::assets::common::export_class_name(&skin_pkg, e).eq_ignore_ascii_case("Texture")
        })
        .map(|(i, e)| (i, e.object_name.as_str()))
        .collect();
    let names: Vec<&str> = tex.iter().map(|(_, n)| *n).collect();
    let slots: Vec<(usize, i32, u32)> = closure
        .character
        .mesh
        .materials
        .iter()
        .enumerate()
        .filter(|(i, _)| closure.textures.get(*i).is_some_and(Option::is_none))
        .map(|(i, m)| (i, m.skin_index, m.poly_flags))
        .collect();
    let indices: Vec<i32> = slots.iter().map(|(_, s, _)| *s).collect();
    let picks = match_numbered_skin(&names, &indices);
    let mut resolved = 0;
    for ((i, _, flags), pick) in slots.into_iter().zip(picks) {
        let Some(n) = pick else { continue };
        let Ok(texture) = crate::assets::read_texture(&skin_data, &skin_pkg, tex[n].0) else {
            continue;
        };
        let line = closure.manifest.entries.len() + i - closure.textures.len();
        assign_slot_texture(closure, i, line, texture, flags);
        resolved += 1;
    }
    if resolved > 0 {
        closure
            .report
            .preserve(format!("{resolved} slot(s) skinned from {mesh}skins.utx"));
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
    Some(
        crate::assets::common::import_chain(pkg, index)?
            .first()?
            .to_string(),
    )
}

struct SliceUe2Resolver<'a> {
    pkg: &'a Package,
    data: &'a [u8],
    extra: &'a [(&'a Package, &'a [u8])],
}

impl ue2::material::Ue2PackageResolver for SliceUe2Resolver<'_> {
    fn resolve_ref(
        &mut self,
        from_pkg: Option<&str>,
        reference: ObjectRef,
    ) -> Option<(Option<String>, usize)> {
        let cur_pkg = self.get_package(from_pkg)?.0;
        match reference {
            ObjectRef::Null => None,
            ObjectRef::Export(i) => {
                cur_pkg.exports.get(i as usize)?;
                Some((from_pkg.map(str::to_string), i as usize))
            }
            ObjectRef::Import(i) => {
                let imp = cur_pkg.imports.get(i as usize)?;
                let name = imp.object_name.clone();
                let class = imp.class_name.clone();
                let find_in = |p: &Package| -> Option<usize> {
                    p.exports
                        .iter()
                        .position(|e| {
                            e.object_name.eq_ignore_ascii_case(&name)
                                && export_class_name(p, e).eq_ignore_ascii_case(&class)
                        })
                        .or_else(|| {
                            (class.eq_ignore_ascii_case("Material")
                                || ue2::material::is_ue2_material_class(&class))
                            .then(|| {
                                p.exports.iter().position(|e| {
                                    e.object_name.eq_ignore_ascii_case(&name)
                                        && ue2::material::is_ue2_material_class(&export_class_name(
                                            p, e,
                                        ))
                                })
                            })
                            .flatten()
                        })
                };
                if let Some(idx) = find_in(self.pkg) {
                    return Some((None, idx));
                }
                for (k, (p, _)) in self.extra.iter().enumerate() {
                    if let Some(idx) = find_in(p) {
                        return Some((Some(format!("extra:{k}")), idx));
                    }
                }
                None
            }
        }
    }

    fn get_package(&mut self, owner: Option<&str>) -> Option<(&Package, &[u8])> {
        match owner {
            None => Some((self.pkg, self.data)),
            Some(tag) => {
                let idx: usize = tag.strip_prefix("extra:")?.parse().ok()?;
                self.extra.get(idx).map(|&(p, d)| (p, d))
            }
        }
    }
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
    let is_ue2 = pkg.header.generation == crate::package::EngineGeneration::Ue2;
    closure.emissive_textures = vec![None; slot_count];
    closure.reflections = vec![None; slot_count];

    for (i, slot) in closure.character.mesh.materials.iter().enumerate() {
        let reference = ObjectRef::from_raw(slot.texture_ref);
        let mut tex_name = object_name(pkg, reference);
        let mut ue2_material = None;
        let mut resolved = None;
        if is_ue2 && slot.texture_ref != 0 {
            let mut resolver = SliceUe2Resolver {
                pkg,
                data,
                extra: skin_packages,
            };
            let target = resolver.resolve_ref(None, reference);
            if let Some((owner, idx)) = target {
                if let Some(res) = ue2::material::resolve_ue2_material(
                    owner.as_deref(),
                    idx,
                    &mut resolver,
                    slot.poly_flags,
                ) {
                    if res.diffuse.is_some() {
                        closure.emissive_textures[i] = res.emissive.clone();
                        closure.reflections[i] = res.reflection.clone();
                    }
                    resolved = res.diffuse.or(res.emissive);
                    if resolved.is_some() {
                        ue2_material = Some(res.material);
                    }
                }
            }
        } else if let ObjectRef::Export(index) = reference {
            let index = index as usize;
            if let Some(exp) = pkg.exports.get(index) {
                let class = export_class_name(pkg, exp);
                if class.eq_ignore_ascii_case("Texture") {
                    resolved = crate::assets::read_texture(data, pkg, index).ok();
                } else if is_ue1_procedural_wrapper(&class) {
                    let packages: Vec<(&Package, &[u8])> = std::iter::once((pkg, data))
                        .chain(skin_packages.iter().copied())
                        .collect();
                    let mut visited = std::collections::HashSet::new();
                    resolved = match resolve_export_chain(&packages, 0, index, &mut visited) {
                        ChainResolve::Found(tex) => Some(tex),
                        ChainResolve::Cycled | ChainResolve::Missing => None,
                    };
                }
            }
        }
        if resolved.is_none() {
            resolved = resolve_texture(&tex_name, pkg, data, skin_packages);
        }
        // UC2 meshes keep no skin reference (the character class assigns it):
        // use the class's default skin, then the skin package's
        // `<Mesh>_Diffuse` / `<Mesh>` texture.
        if resolved.is_none() && pkg.header.is_uc2() {
            let mesh = &closure.character.mesh.name;
            if let Some(skin) = ue2::uc2_skins::default_skin(mesh, i) {
                if let Some(res) =
                    resolve_named_ue2_material(skin, pkg, data, skin_packages, slot.poly_flags)
                {
                    closure
                        .report
                        .defaulted(format!("skin {skin} is UC2's default for {mesh}"));
                    if res.diffuse.is_some() {
                        closure.emissive_textures[i] = res.emissive.clone();
                        closure.reflections[i] = res.reflection.clone();
                    }
                    resolved = res.diffuse.or(res.emissive);
                    if resolved.is_some() {
                        tex_name = skin.to_string();
                        ue2_material = Some(res.material);
                    }
                }
            }
        }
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
        let had_ue2_material = ue2_material.is_some();
        let mut material = ue2_material.unwrap_or_else(|| {
            translate_legacy_to_pbr(
                &format!("slot_{i}_{tex_name}"),
                resolved.clone(),
                None,
                None,
                slot.poly_flags,
                false,
            )
        });
        if material.base_color_map.is_none() && !tex_name.starts_with('<') {
            material.base_color_map = Some(tex_name);
        }
        if (material.metallic - 0.85).abs() < 1e-6
            && (material.roughness - 0.2).abs() < 1e-6
            && material
                .fidelity_note
                .as_deref()
                .is_some_and(|n| n.contains("PF_Environment"))
        {
            closure
                .report
                .defaulted("chrome metallic 0.85 / roughness 0.2 (PF_Environment)");
        } else if !had_ue2_material
            || ((material.roughness - 0.8).abs() < 1e-6 && material.metallic.abs() < 1e-6)
        {
            closure.report.defaulted("roughness 0.8");
            closure.report.defaulted("metallic 0.0");
        }
        closure.materials.push(Some(material));
        closure.textures.push(resolved);
    }
}

/// Resolve a UE2 material by object name from `pkg` or one of `extra`.
fn resolve_named_ue2_material(
    name: &str,
    pkg: &Package,
    data: &[u8],
    extra: &[(&Package, &[u8])],
    poly_flags: u32,
) -> Option<ue2::material::ResolvedUe2Material> {
    let find = |p: &Package| {
        p.exports.iter().position(|e| {
            e.object_name.eq_ignore_ascii_case(name)
                && ue2::material::is_ue2_material_class(&export_class_name(p, e))
        })
    };
    let (owner, idx) = find(pkg).map(|i| (None, i)).or_else(|| {
        extra
            .iter()
            .enumerate()
            .find_map(|(k, (p, _))| Some((Some(format!("extra:{k}")), find(p)?)))
    })?;
    let mut resolver = SliceUe2Resolver { pkg, data, extra };
    ue2::material::resolve_ue2_material(owner.as_deref(), idx, &mut resolver, poly_flags)
}

const MAX_PROCEDURAL_WRAPPER_DEPTH: usize = 8;

fn is_ue1_procedural_wrapper(class: &str) -> bool {
    class.eq_ignore_ascii_case("ScriptedTexture")
        || class.eq_ignore_ascii_case("WetTexture")
        || class.eq_ignore_ascii_case("IceTexture")
}

enum ChainResolve {
    Found(IrTexture),
    Cycled,
    Missing,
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
    let packages: Vec<(&Package, &[u8])> = std::iter::once((pkg, data))
        .chain(extra.iter().copied())
        .collect();
    let mut visited = std::collections::HashSet::new();
    match resolve_name_chain(&packages, name, None, None, &mut visited) {
        ChainResolve::Found(tex) => Some(tex),
        ChainResolve::Cycled | ChainResolve::Missing => None,
    }
}

/// Resolve a texture by name across `packages` in precedence order, following
/// `ScriptedTexture`, `WetTexture`, and `IceTexture` backing chains before
/// falling back to any wrapper's own mips. When `skip_pkg` is `Some(k)`, that
/// package is skipped (used for external `ObjectRef::Import` lookups so an
/// import never resolves to an unrelated local export in the importing
/// package). When `prefer_outer` is `Some(group)`, an export whose outer group
/// matches `group` is preferred.
fn resolve_name_chain(
    packages: &[(&Package, &[u8])],
    name: &str,
    skip_pkg: Option<usize>,
    prefer_outer: Option<&str>,
    visited: &mut std::collections::HashSet<(usize, usize)>,
) -> ChainResolve {
    let mut hit_cycle = false;
    let try_pass = |require_outer: Option<&str>,
                    visited: &mut std::collections::HashSet<(usize, usize)>,
                    hit_cycle: &mut bool|
     -> Option<IrTexture> {
        for (p_idx, &(p, _)) in packages.iter().enumerate() {
            if skip_pkg == Some(p_idx) {
                continue;
            }
            if let Some(exp_idx) =
                find_texture_export_in_pkg(p, name, p_idx, require_outer, visited)
            {
                match resolve_export_chain(packages, p_idx, exp_idx, visited) {
                    ChainResolve::Found(tex) => return Some(tex),
                    ChainResolve::Cycled => *hit_cycle = true,
                    ChainResolve::Missing => {}
                }
            }
        }
        None
    };
    if let Some(group) = prefer_outer {
        if let Some(tex) = try_pass(Some(group), visited, &mut hit_cycle) {
            return ChainResolve::Found(tex);
        }
    }
    if let Some(tex) = try_pass(None, visited, &mut hit_cycle) {
        return ChainResolve::Found(tex);
    }
    if hit_cycle {
        ChainResolve::Cycled
    } else {
        ChainResolve::Missing
    }
}

fn find_texture_export_in_pkg(
    pkg: &Package,
    name: &str,
    p_idx: usize,
    require_outer: Option<&str>,
    visited: &std::collections::HashSet<(usize, usize)>,
) -> Option<usize> {
    let matches_outer = |e: &crate::package::ExportEntry| match require_outer {
        None => true,
        Some(group) => !e.outer.is_null() && object_name(pkg, e.outer).eq_ignore_ascii_case(group),
    };
    let named = |i: usize, e: &crate::package::ExportEntry| {
        !visited.contains(&(p_idx, i))
            && e.object_name.eq_ignore_ascii_case(name)
            && matches_outer(e)
    };
    pkg.exports
        .iter()
        .enumerate()
        .position(|(i, e)| {
            named(i, e)
                && export_class_name(pkg, e)
                    .to_ascii_lowercase()
                    .ends_with("texture")
        })
        .or_else(|| {
            pkg.exports.iter().enumerate().position(|(i, e)| {
                named(i, e)
                    && crate::diagnose::ExportKind::of_class(&export_class_name(pkg, e))
                        == crate::diagnose::ExportKind::Texture
            })
        })
}

/// Immediate non-root outer group name of an import (if the import lives in
/// `RootPkg.Group.Object` rather than directly under `RootPkg.Object`).
fn import_outer_group(pkg: &Package, imp_idx: usize) -> Option<String> {
    let imp = pkg.imports.get(imp_idx)?;
    let ObjectRef::Import(parent_idx) = imp.outer else {
        return None;
    };
    let parent = pkg.imports.get(parent_idx as usize)?;
    (!parent.outer.is_null()).then(|| parent.object_name.clone())
}

fn resolve_export_chain(
    packages: &[(&Package, &[u8])],
    p_idx: usize,
    exp_idx: usize,
    visited: &mut std::collections::HashSet<(usize, usize)>,
) -> ChainResolve {
    let Some((p, bytes)) = packages.get(p_idx).copied() else {
        return ChainResolve::Missing;
    };
    let Some(exp) = p.exports.get(exp_idx) else {
        return ChainResolve::Missing;
    };
    if visited.len() >= MAX_PROCEDURAL_WRAPPER_DEPTH || !visited.insert((p_idx, exp_idx)) {
        return ChainResolve::Cycled;
    }
    let is_root = visited.len() == 1;
    let class = export_class_name(p, exp);
    let result = if is_ue1_procedural_wrapper(&class) {
        let refs = procedural_source_refs(p, bytes, exp, &class);
        let mut hit_cycle = false;
        let mut found = None;
        for src in refs.iter().copied() {
            let step = match src {
                ObjectRef::Null => ChainResolve::Missing,
                ObjectRef::Export(i) => resolve_export_chain(packages, p_idx, i as usize, visited),
                ObjectRef::Import(imp_idx) => {
                    let src_name = object_name(p, src);
                    let outer_group = import_outer_group(p, imp_idx as usize);
                    resolve_name_chain(
                        packages,
                        &src_name,
                        Some(p_idx),
                        outer_group.as_deref(),
                        visited,
                    )
                }
            };
            match step {
                ChainResolve::Found(tex) => {
                    found = Some(tex);
                    break;
                }
                ChainResolve::Cycled => hit_cycle = true,
                ChainResolve::Missing => {}
            }
        }
        if let Some(tex) = found {
            ChainResolve::Found(tex)
        } else if !hit_cycle || is_root {
            match crate::assets::read_texture(bytes, p, exp_idx) {
                Ok(tex) => ChainResolve::Found(tex),
                Err(_) if hit_cycle => ChainResolve::Cycled,
                Err(_) => ChainResolve::Missing,
            }
        } else {
            ChainResolve::Cycled
        }
    } else {
        match crate::assets::read_texture(bytes, p, exp_idx) {
            Ok(tex) => ChainResolve::Found(tex),
            Err(_) => ChainResolve::Missing,
        }
    };
    visited.remove(&(p_idx, exp_idx));
    result
}

/// Candidate static backing texture references (`SourceTexture`, and
/// `GlassTexture` fallback for `IceTexture`) of a `ScriptedTexture`,
/// `WetTexture`, or `IceTexture` export, in priority order.
fn procedural_source_refs(
    pkg: &Package,
    data: &[u8],
    export: &crate::package::ExportEntry,
    class: &str,
) -> Vec<ObjectRef> {
    use crate::assets::common::{export_reader, read_property_list_ue12, skip_state_frame};
    let Ok(mut r) = export_reader(pkg, export, data) else {
        return Vec::new();
    };
    if skip_state_frame(&mut r, export).is_err() {
        return Vec::new();
    }
    let Ok(props) = read_property_list_ue12(&mut r, pkg) else {
        return Vec::new();
    };
    let find_obj = |prop_name: &str| {
        props
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(prop_name))?
            .as_object()
            .filter(|o| !o.is_null())
    };
    let mut refs = Vec::with_capacity(2);
    if let Some(src) = find_obj("SourceTexture") {
        refs.push(src);
    }
    if class.eq_ignore_ascii_case("IceTexture") {
        if let Some(glass) = find_obj("GlassTexture") {
            refs.push(glass);
        }
    }
    refs
}

/// Load an Unreal II Golem `.gem` (`LGEM`) character/weapon/creature closure:
/// mesh, skeleton, animations (from `source_path`, `extra_gems`, or bounded
/// companion `*Anims.gem` discovery), and resolved `.utx` slot textures.
pub fn load_golem_closure(
    source_path: &std::path::Path,
    data: &[u8],
    asset_name: Option<&str>,
    extra_gems: &[(&std::path::Path, &[u8])],
    skin_packages: &[(&Package, &[u8])],
    search_dirs: &[std::path::PathBuf],
) -> Result<CharacterClosure> {
    use crate::assets::golem::{self, GolemCharacterData, GolemFile};

    let abs_source = std::fs::canonicalize(source_path).unwrap_or_else(|_| {
        if source_path.is_relative() {
            std::env::current_dir()
                .map(|cwd| cwd.join(source_path))
                .unwrap_or_else(|_| source_path.to_path_buf())
        } else {
            source_path.to_path_buf()
        }
    });

    let primary = GolemFile::parse(data)?;
    let explicit_bytes: Vec<&[u8]> = extra_gems.iter().map(|(_, b)| *b).collect();
    let mut parsed_extra: Vec<GolemFile<'_>> = Vec::with_capacity(explicit_bytes.len());
    for bytes in &explicit_bytes {
        parsed_extra.push(GolemFile::parse(bytes)?);
    }

    // Bounded companion animation/hierarchy/geometry discovery when `primary` has
    // unsatisfied imports or no local animations.
    let has_local_anims = primary
        .objects
        .iter()
        .any(|o| o.class_name == "GemBoneFrames");
    let imported_scripts = primary.imported_by_class("GemScripts");
    let mut missing_objects: Vec<(String, String)> = Vec::new();
    for class_name in [
        "GemVertices",
        "GemTriangles",
        "GemBonePoints",
        "GemTexUVFrames",
        "GemMaterials",
        "GemBoneHierarchy",
    ] {
        for name in primary.imported_by_class(class_name) {
            let already_provided = parsed_extra.iter().any(|gf| {
                gf.objects.iter().any(|o| {
                    o.name.eq_ignore_ascii_case(&name)
                        && o.class_name.eq_ignore_ascii_case(class_name)
                })
            });
            if !already_provided {
                missing_objects.push((name, class_name.to_string()));
            }
        }
    }

    let need_anims = !has_local_anims && parsed_extra.is_empty() && !imported_scripts.is_empty();
    let mut companion_buffers: Vec<Vec<u8>> = Vec::new();
    if need_anims || !missing_objects.is_empty() {
        companion_buffers = discover_golem_companions(
            &abs_source,
            if need_anims { &imported_scripts } else { &[] },
            &missing_objects,
        );
    }
    let mut companion_parsed: Vec<GolemFile<'_>> =
        Vec::with_capacity(parsed_extra.len() + companion_buffers.len());
    for buf in &companion_buffers {
        if let Ok(gf) = GolemFile::parse(buf) {
            companion_parsed.push(gf);
        }
    }
    let mut extra_refs: Vec<&GolemFile<'_>> = Vec::new();
    extra_refs.extend(parsed_extra.iter());
    extra_refs.extend(companion_parsed.iter());

    let GolemCharacterData {
        character,
        material_slots,
        skeleton_warning,
        static_mesh_attachments,
        bone_bind_world_pos,
        ..
    } = golem::read_golem_character(&primary, asset_name, &extra_refs)?;

    let source = CharacterSource::Unreal2Golem {
        path: abs_source.display().to_string(),
        blueprint: Some(character.name.clone()),
    };
    let mut closure = CharacterClosure::new(source, character);
    if let Some(warn) = skeleton_warning {
        closure.report.defaulted(warn);
    }
    closure.manifest.entries.push(ClosureManifestEntry {
        source_name: closure.character.name.clone(),
        source_class: "GemBlueprint".into(),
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
                .unwrap_or_else(|| "GemBoneFrames".into()),
            source_class: "GemBoneFrames".into(),
            required: false,
            target_name: None,
            status: format!(
                "resolved ({} sequences)",
                closure.character.animations.len()
            ),
        });
    }

    let golem_dirs = g_collect_golem_dirs(&abs_source, search_dirs);
    resolve_golem_slots(
        &mut closure,
        &abs_source,
        &material_slots,
        skin_packages,
        &golem_dirs,
    );
    if !static_mesh_attachments.is_empty() {
        attach_golem_static_meshes(
            &mut closure,
            &static_mesh_attachments,
            &bone_bind_world_pos,
            &golem_dirs,
        );
    }
    Ok(closure)
}

fn g_collect_golem_dirs(
    abs_source: &std::path::Path,
    search_dirs: &[std::path::PathBuf],
) -> Vec<std::path::PathBuf> {
    let mut dirs = search_dirs.to_vec();
    let mut cur = abs_source.parent();
    for _ in 0..5 {
        let Some(dir) = cur else { break };
        for sub in ["StaticMeshes", "staticmeshes", "textures", "Textures"] {
            let cand = dir.join(sub);
            if cand.is_dir() && !dirs.contains(&cand) {
                dirs.push(cand);
            }
        }
        cur = dir.parent();
    }
    dirs
}

fn discover_golem_companions(
    source_path: &std::path::Path,
    imported_scripts: &[String],
    imported_objects: &[(String, String)],
) -> Vec<Vec<u8>> {
    use crate::assets::golem::GolemFile;

    let Some(parent) = source_path.parent() else {
        return Vec::new();
    };
    let mut dirs = vec![parent.to_path_buf()];
    if let Some(grand) = parent.parent() {
        dirs.push(grand.join("Biped"));
        dirs.push(grand.to_path_buf());
        // Cross-category siblings under Meshes/{Characters,Creatures,Weapons,Decorations}
        // when an imported object name prefix matches a sibling subfolder (e.g. KaiTransformation -> Creatures/Tosc).
        if let Some(meshes_root) = grand.parent() {
            for cat in ["Creatures", "Characters", "Decorations", "Weapons"] {
                let cat_dir = meshes_root.join(cat);
                if let Ok(subs) = std::fs::read_dir(&cat_dir) {
                    for sub in subs.flatten() {
                        let sp = sub.path();
                        if !sp.is_dir() || dirs.contains(&sp) {
                            continue;
                        }
                        let sub_low = sub.file_name().to_string_lossy().to_ascii_lowercase();
                        let matches_import = !sub_low.is_empty()
                            && imported_objects
                                .iter()
                                .any(|(n, _)| n.to_ascii_lowercase().starts_with(&sub_low));
                        if matches_import {
                            dirs.push(sp);
                        }
                    }
                }
            }
        }
    }

    let mut candidates = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path == source_path || !path.is_file() {
                continue;
            }
            if !path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("gem"))
            {
                continue;
            }
            if !candidates.contains(&path) {
                candidates.push(path);
            }
        }
    }

    // Rank candidates matching imported object prefixes or script names first.
    candidates.sort_by_key(|p| {
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let exact_obj = !stem.is_empty()
            && imported_objects
                .iter()
                .any(|(n, _)| n.to_ascii_lowercase().starts_with(&stem));
        let exact_script = !stem.is_empty()
            && imported_scripts.iter().any(|s| {
                let sl = s.to_ascii_lowercase();
                !sl.is_empty() && (sl.starts_with(&stem) || stem.contains(&sl))
            });
        let anim_like = stem.contains("anim");
        let rank = if exact_obj {
            0u8
        } else if exact_script {
            1
        } else if anim_like {
            2
        } else {
            3
        };
        (rank, stem)
    });
    candidates.truncate(32);

    let mut remaining_objs: Vec<(String, String)> = imported_objects.to_vec();
    let mut found_anim = imported_scripts.is_empty();
    let mut out = Vec::new();
    for path in candidates {
        if remaining_objs.is_empty() && found_anim {
            break;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(gf) = GolemFile::parse(&bytes) else {
            continue;
        };
        let provides_obj = remaining_objs.iter().any(|(name, cls)| {
            gf.objects.iter().any(|o| {
                o.name.eq_ignore_ascii_case(name) && o.class_name.eq_ignore_ascii_case(cls)
            })
        });
        let provides_script = !imported_scripts.is_empty()
            && gf.objects.iter().any(|o| {
                o.class_name == "GemScripts"
                    && imported_scripts
                        .iter()
                        .any(|s| s.eq_ignore_ascii_case(&o.name))
            })
            && gf.objects.iter().any(|o| o.class_name == "GemBoneFrames");
        if provides_obj || provides_script {
            if provides_obj {
                remaining_objs.retain(|(name, cls)| {
                    !gf.objects.iter().any(|o| {
                        o.name.eq_ignore_ascii_case(name) && o.class_name.eq_ignore_ascii_case(cls)
                    })
                });
            }
            if provides_script {
                found_anim = true;
            }
            out.push(bytes);
        }
    }
    out
}

fn resolve_golem_slots(
    closure: &mut CharacterClosure,
    source_path: &std::path::Path,
    material_slots: &[crate::assets::golem::GolemMaterialSlot],
    skin_packages: &[(&Package, &[u8])],
    search_dirs: &[std::path::PathBuf],
) {
    use crate::convert::map::{resolve_package_object_material, PackageSearch};

    let mut dirs = search_dirs.to_vec();
    let mut cur = source_path.parent();
    for _ in 0..5 {
        let Some(dir) = cur else { break };
        for sub in ["textures", "Textures"] {
            let cand = dir.join(sub);
            if cand.is_dir() && !dirs.contains(&cand) {
                dirs.push(cand);
            }
        }
        cur = dir.parent();
    }

    let mut search = PackageSearch::new(dirs);
    // Inspect only the file name and up to 2 immediate parent directories so user
    // home folder names do not skew preferred category package selection.
    let local_scope: String = source_path
        .components()
        .rev()
        .take(3)
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("/");
    let preferred_pkg = if local_scope.contains("weapon") {
        "GlmWeaponsT"
    } else if local_scope.contains("creature") {
        "GlmCreaturesT"
    } else if local_scope.contains("decoration") {
        "GlmDecorationsT"
    } else if local_scope.contains("projectile") {
        "GlmProjectilesT"
    } else {
        "GlmCharactersT"
    };
    let fallback_pkgs = [
        preferred_pkg,
        "MattT",
        "GlmCharactersT",
        "GlmCreaturesT",
        "GlmWeaponsT",
        "GlmDecorationsT",
        "GlmProjectilesT",
        "CharacterFXT",
        "WeaponFXT",
        "XMPT",
        "JamesT",
        "GrantT",
        "GraysonT",
        "MalekythT",
        "ScottT",
        "TedT",
        "ryanT",
    ];

    let slot_count = closure.character.mesh.materials.len();
    closure.textures = Vec::with_capacity(slot_count);
    closure.materials = Vec::with_capacity(slot_count);
    type GolemSlotEntry = Option<(IrTexture, Option<IrMaterial>)>;
    let mut tex_cache: std::collections::HashMap<(Option<String>, String), GolemSlotEntry> =
        std::collections::HashMap::new();

    for (i, slot) in closure.character.mesh.materials.iter().enumerate() {
        let meta = material_slots.get(i);
        let mat_path = meta.and_then(|m| m.material_path.as_deref());
        let tex_name = meta.and_then(|m| m.texture_name.as_deref());

        let cache_key = (
            mat_path.map(str::to_ascii_lowercase),
            tex_name.unwrap_or("").to_ascii_lowercase(),
        );
        let entry = if let Some(cached) = tex_cache.get(&cache_key) {
            cached.clone()
        } else {
            let mut found: Option<(IrTexture, Option<IrMaterial>)> = None;
            // Let explicit `--skins` `.utx` packages override stock textures/materials.
            if !skin_packages.is_empty() {
                if let Some(tname) = tex_name {
                    for &(p, bytes) in skin_packages {
                        if let Ok(t) = p.texture_by_name(tname, bytes) {
                            found = Some((t, None));
                            break;
                        }
                    }
                }
                if found.is_none() {
                    if let Some(obj_name) = mat_path.and_then(|f| f.split('.').next_back()) {
                        for &(p, bytes) in skin_packages {
                            if let Ok(t) = p.texture_by_name(obj_name, bytes) {
                                found = Some((t, None));
                                break;
                            }
                        }
                    }
                }
            }
            if found.is_none() {
                if let Some(full) = mat_path {
                    let parts: Vec<&str> = full.split('.').collect();
                    if parts.len() >= 2 {
                        let pkg_name = parts[0];
                        let obj_name = parts[parts.len() - 1];
                        let group_name = (parts.len() >= 3).then_some(parts[parts.len() - 2]);
                        if let Some(res) = resolve_package_object_material(
                            pkg_name,
                            group_name,
                            obj_name,
                            &mut search,
                        ) {
                            if let Some(tex) = res.diffuse.or(res.emissive) {
                                found = Some((tex, Some(res.material)));
                            }
                        }
                    }
                }
            }
            if found.is_none() {
                // Unreal II ships some skins only as `<name>_Default`
                // (`ScientistBody` -> `ScientistBody_Default`).
                let names = tex_name
                    .map(|t| vec![t.to_string(), format!("{t}_Default")])
                    .unwrap_or_default();
                'names: for tname in &names {
                    let mut fallback_tried_preferred = false;
                    for pkg_name in fallback_pkgs {
                        if pkg_name == preferred_pkg && !fallback_tried_preferred {
                            fallback_tried_preferred = true;
                        } else if pkg_name == preferred_pkg {
                            continue;
                        }
                        if let Some(res) =
                            resolve_package_object_material(pkg_name, None, tname, &mut search)
                        {
                            if let Some(tex) = res.diffuse.or(res.emissive) {
                                found = Some((tex, Some(res.material)));
                                break 'names;
                            }
                        }
                    }
                }
            }
            tex_cache.insert(cache_key, found.clone());
            found
        };

        let (resolved, mat_override) = match entry {
            Some((tex, mat)) => (Some(tex), mat),
            None => (None, None),
        };
        let label = mat_path
            .or(tex_name)
            .or_else(|| meta.map(|m| m.slot_name.as_str()))
            .unwrap_or("Untextured")
            .to_string();
        let status = if resolved.is_some() {
            "resolved"
        } else {
            "unresolved"
        };
        closure.manifest.entries.push(ClosureManifestEntry {
            source_name: label.clone(),
            source_class: "Texture".into(),
            required: false,
            target_name: resolved.as_ref().map(|t| t.name.clone()),
            status: status.into(),
        });
        let material = match mat_override {
            Some(mut m) => {
                m.name = format!("slot_{i}_{label}");
                m
            }
            None => translate_legacy_to_pbr(
                &format!("slot_{i}_{label}"),
                resolved.clone(),
                None,
                None,
                slot.poly_flags,
                false,
            ),
        };
        closure.materials.push(Some(material));
        closure.textures.push(resolved);
    }
}

fn golem_attachment_material(
    material: Option<&IrMaterial>,
    texture: &IrTexture,
    mesh_name: &str,
    slot: usize,
) -> IrMaterial {
    material.cloned().unwrap_or_else(|| {
        translate_legacy_to_pbr(
            &format!("attach_{slot}_{mesh_name}"),
            Some(texture.clone()),
            None,
            None,
            0,
            false,
        )
    })
}

/// Resolve Unreal II `AttachStaticMesh` parts (`.usx` `StaticMesh` objects) onto
/// their target skeleton bones. Replace dummy `<=3`-vertex placeholder rigs cleanly
/// once at least one static-mesh part attaches successfully.
fn attach_golem_static_meshes(
    closure: &mut CharacterClosure,
    attachments: &[crate::assets::golem::GolemStaticMeshAttachment],
    bone_bind_world_pos: &[[f32; 3]],
    search_dirs: &[std::path::PathBuf],
) {
    use crate::convert::map::{load_static_mesh, PackageSearch};
    use crate::ir::{IrInfluence, IrMeshMaterial, IrMeshSection, IrVertex};

    let mut search = PackageSearch::new(search_dirs.to_vec());
    let mut usx_cache: std::collections::HashMap<
        String,
        Option<crate::convert::map::SharedPackage>,
    > = std::collections::HashMap::new();

    let is_dummy =
        closure.character.mesh.vertices.len() <= 3 && closure.character.mesh.indices.len() <= 3;
    let fallback_slot = closure
        .textures
        .iter()
        .position(Option::is_some)
        .map(|i| i as i32);

    let mut new_verts: Vec<IrVertex> = Vec::new();
    let mut new_indices: Vec<u32> = Vec::new();
    let mut new_sections: Vec<IrMeshSection> = Vec::new();
    let base_vertex = if is_dummy {
        0u32
    } else {
        closure.character.mesh.vertices.len() as u32
    };
    let base_index = if is_dummy {
        0u32
    } else {
        closure.character.mesh.indices.len() as u32
    };
    let mut attached_count = 0usize;

    for att in attachments {
        let mut parts = att.static_mesh_path.split('.');
        let Some(pkg_name) = parts.next().filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(mesh_name) = att
            .static_mesh_path
            .rsplit('.')
            .next()
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        let key = pkg_name.to_ascii_lowercase();
        if !usx_cache.contains_key(&key) {
            let loaded = search.take(pkg_name);
            usx_cache.insert(key.clone(), loaded);
        }
        let Some(Some(usx)) = usx_cache.get(&key) else {
            closure.manifest.entries.push(ClosureManifestEntry {
                source_name: att.static_mesh_path.clone(),
                source_class: "StaticMesh".into(),
                required: false,
                target_name: None,
                status: "unresolved (package not found)".into(),
            });
            continue;
        };
        let Ok(sm) = load_static_mesh(&usx.0, &usx.1, mesh_name, &mut search) else {
            closure.manifest.entries.push(ClosureManifestEntry {
                source_name: att.static_mesh_path.clone(),
                source_class: "StaticMesh".into(),
                required: false,
                target_name: None,
                status: "unresolved (mesh not found)".into(),
            });
            continue;
        };
        if sm.mesh.vertices.is_empty() || sm.mesh.indices.is_empty() {
            continue;
        }

        let bone_idx = match closure
            .character
            .skeleton
            .bones
            .iter()
            .position(|b| b.name.eq_ignore_ascii_case(&att.node_name))
        {
            Some(i) => i,
            None => {
                closure.report.defaulted(format!(
                    "attachment bone `{}` not found for `{}`; bound to root bone",
                    att.node_name, att.static_mesh_path
                ));
                0
            }
        };
        let bp = bone_bind_world_pos
            .get(bone_idx)
            .copied()
            .unwrap_or([0.0, 0.0, 0.0]);
        let infl = vec![IrInfluence {
            bone: bone_idx as u32,
            weight: 1.0,
        }];

        let v_offset = base_vertex + new_verts.len() as u32;
        for v in &sm.mesh.vertices {
            // StaticMesh (+X forward, +Y right, +Z up) -> Golem facing (+Y forward, -X right, +Z up).
            new_verts.push(IrVertex {
                position: [
                    bp[0] - v.position[1],
                    bp[1] + v.position[0],
                    bp[2] + v.position[2],
                ],
                normal: [-v.normal[1], v.normal[0], v.normal[2]],
                uv: v.uv,
                influences: infl.clone(),
            });
        }

        let i_offset = base_index + new_indices.len() as u32;
        new_indices.extend(sm.mesh.indices.iter().map(|&idx| v_offset + idx));

        // Map StaticMesh sections onto resolved `.usx` textures or fall back to the
        // `.gem` blueprint's resolved primary texture slot.
        let mut slot_remap: Vec<i32> = Vec::with_capacity(sm.textures.len().max(1));
        for si in 0..sm.textures.len().max(1) {
            let tex = sm.textures.get(si).and_then(|t| t.clone());
            if let Some(t) = tex {
                let new_slot = closure.textures.len();
                let mat = golem_attachment_material(
                    sm.materials.get(si).and_then(Option::as_ref),
                    &t,
                    mesh_name,
                    new_slot,
                );
                closure.textures.push(Some(t));
                closure.materials.push(Some(mat));
                closure.character.mesh.materials.push(IrMeshMaterial {
                    poly_flags: 0,
                    texture_ref: 0,
                    skin_index: new_slot as i32,
                });
                slot_remap.push(new_slot as i32);
            } else if let Some(fb) = fallback_slot {
                slot_remap.push(fb);
            } else {
                let new_slot = closure.textures.len();
                let mat = translate_legacy_to_pbr(
                    &format!("attach_{new_slot}_{mesh_name}"),
                    None,
                    None,
                    None,
                    0,
                    false,
                );
                closure.textures.push(None);
                closure.materials.push(Some(mat));
                closure.character.mesh.materials.push(IrMeshMaterial {
                    poly_flags: 0,
                    texture_ref: 0,
                    skin_index: new_slot as i32,
                });
                slot_remap.push(new_slot as i32);
            }
        }

        if sm.mesh.sections.is_empty() {
            new_sections.push(IrMeshSection {
                material_index: slot_remap.first().copied().unwrap_or(0),
                first_index: i_offset,
                index_count: sm.mesh.indices.len() as u32,
            });
        } else {
            for sec in &sm.mesh.sections {
                let mapped = usize::try_from(sec.material_index)
                    .ok()
                    .and_then(|i| slot_remap.get(i).copied())
                    .unwrap_or_else(|| slot_remap.first().copied().unwrap_or(0));
                new_sections.push(IrMeshSection {
                    material_index: mapped,
                    first_index: i_offset + sec.first_index,
                    index_count: sec.index_count,
                });
            }
        }

        attached_count += 1;
        closure.manifest.entries.push(ClosureManifestEntry {
            source_name: att.static_mesh_path.clone(),
            source_class: "StaticMesh".into(),
            required: false,
            target_name: Some(att.node_name.clone()),
            status: "resolved".into(),
        });
    }

    if attached_count > 0 {
        if is_dummy {
            closure.character.mesh.vertices = new_verts;
            closure.character.mesh.indices = new_indices;
            closure.character.mesh.sections = new_sections;
        } else {
            closure.character.mesh.vertices.extend(new_verts);
            closure.character.mesh.indices.extend(new_indices);
            closure.character.mesh.sections.extend(new_sections);
        }
        closure.character.sync_mesh_skeleton();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn character_with_slots(refs: &[i32]) -> CharacterClosure {
        let mut character = IrCharacter::new("Player");
        for (i, &texture_ref) in refs.iter().enumerate() {
            character.mesh.materials.push(crate::ir::IrMeshMaterial {
                texture_ref,
                skin_index: i as i32,
                poly_flags: 0,
            });
        }
        CharacterClosure::new(
            CharacterSource::Ue1Package {
                path: "Player.u".into(),
                package_name: "Player".into(),
                object_name: None,
            },
            character,
        )
    }

    fn p8_package(name: &str, pixel: u8) -> Vec<u8> {
        let mut data =
            crate::package::fixtures::minimal_compact_package(69, false, "Texture", name);
        // Replace the empty export's size and append its offset and one P8 mip.
        *data.last_mut().unwrap() = 18;
        let mut offset = crate::binary::BinaryWriter::new();
        crate::package::compact_index::write_compact_index(&mut offset, data.len() as i32 + 2);
        data.extend(offset.into_bytes());
        data.extend([0, 1, 0, 0, 0, 0, 1, pixel]);
        data.extend(1_i32.to_le_bytes().repeat(2));
        data.extend([0, 0]);
        data
    }

    #[test]
    fn ue1_skin_uses_the_referenced_local_export() {
        let mut data = p8_package("Wall", 16);
        let mut pkg = Package::parse(&data).unwrap();
        let mut second = pkg.exports[0].clone();
        second.serial_offset = data.len() as i64;
        data.extend_from_within(pkg.exports[0].serial_offset as usize..);
        data[second.serial_offset as usize + 7] = 32;
        pkg.exports.push(second);
        let mut closure = character_with_slots(&[1, 2]);
        resolve_slot_textures(&mut closure, &pkg, &data, &[]);
        assert_eq!(closure.textures.len(), 2);
        for (texture, pixel) in closure.textures.iter().zip([16, 32]) {
            assert_eq!(texture.as_ref().unwrap().base().unwrap().pixels[0], pixel);
        }
    }

    #[test]
    fn default_skin_keeps_the_animation_manifest_entry() {
        let data = p8_package("Blue1", 64);
        let pkg = Package::parse(&data).unwrap();
        let mut closure = character_with_slots(&[0]);
        for class in ["SkeletalMesh", "MeshAnimation"] {
            closure.manifest.entries.push(ClosureManifestEntry {
                source_name: class.into(),
                source_class: class.into(),
                required: true,
                target_name: None,
                status: "resolved".into(),
            });
        }
        resolve_slot_textures(&mut closure, &pkg, &data, &[]);
        apply_default_skin(&mut closure, &pkg, &data, "Blue", "Player");
        assert_eq!(closure.manifest.entries[1].source_name, "MeshAnimation");
        assert_eq!(closure.manifest.entries[2].source_name, "Blue1");
        assert_eq!(closure.manifest.entries[2].status, "resolved");
    }

    fn player_with_class_skin(property: &str) -> (Package, Vec<u8>) {
        let mut data = p8_package("Body", 16);
        let mut pkg = Package::parse(&data).unwrap();
        for name in ["Mesh", property] {
            pkg.names.push(crate::package::NameTableEntry {
                name: name.into(),
                ..Default::default()
            });
        }
        let mut mesh = pkg.exports[0].clone();
        mesh.object_name = "Player".into();
        pkg.exports.push(mesh.clone());
        let mut class = mesh;
        class.class = ObjectRef::Null;
        class.object_name = "PlayerClass".into();
        class.serial_offset = data.len() as i64;
        data.extend([0; 20]); // flags and GUID
        data.extend([1, 0x81]); // one dependency
        data.extend([0; 11]); // deep, CRC, imports, within, config name
        data.extend([5, 5, 2, 6, 5, 1, 0]); // Mesh, Skin or MultiSkins[0], None
        class.serial_size = data.len() as i64 - class.serial_offset;
        pkg.exports.push(class);
        (pkg, data)
    }

    #[test]
    fn class_skin_preserves_occupied_secondary_slots() {
        let (pkg, data) = player_with_class_skin("Skin");
        let mut closure = character_with_slots(&[0, -1, 0]);
        finish_ue1_skins(&mut closure, &pkg, &data, 1, &[], &[]);
        let refs: Vec<_> = closure
            .character
            .mesh
            .materials
            .iter()
            .map(|m| m.texture_ref)
            .collect();
        assert_eq!(refs, [1, -1, 1]);
    }

    #[test]
    fn class_skin_stands_in_for_a_procedural_texture() {
        let (mut pkg, data) = player_with_class_skin("Skin");
        let mut import = pkg.imports[0].clone();
        import.object_name = "Shield".into();
        import.class_name = "FireTexture".into();
        pkg.imports.push(import);
        let shield = -(pkg.imports.len() as i32);
        let mut closure = character_with_slots(&[0, shield]);
        finish_ue1_skins(&mut closure, &pkg, &data, 1, &[], &[]);
        assert_eq!(closure.character.mesh.materials[1].texture_ref, 1);
    }

    #[test]
    fn class_skins_still_load_mesh_imports() {
        let (mut pkg, data) = player_with_class_skin("MultiSkins");
        for (name, outer) in [("Shared", ObjectRef::Null), ("Boots", ObjectRef::Import(1))] {
            let mut import = pkg.imports[0].clone();
            import.object_name = name.into();
            import.outer = outer;
            pkg.imports.push(import);
        }
        let id = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("class-skins-{}-{id}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("Shared.utx"), p8_package("Boots", 32)).unwrap();
        let mut closure = character_with_slots(&[0, -3]);
        finish_ue1_skins(
            &mut closure,
            &pkg,
            &data,
            1,
            &[],
            std::slice::from_ref(&root),
        );
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(closure.textures[0].as_ref().unwrap().name, "Body");
        assert_eq!(closure.textures[1].as_ref().unwrap().name, "Boots");
    }

    #[test]
    fn ue3_normal_uses_the_referenced_export() {
        let fixture = crate::package::fixtures::minimal_ue3_package(512, "Texture2D", "Panel_N");
        let mut pkg = Package::parse(&fixture).unwrap();
        for name in ["Format", "ByteProperty"] {
            pkg.names.push(crate::package::NameTableEntry {
                name: name.into(),
                ..Default::default()
            });
        }
        let mut data = Vec::new();
        pkg.exports.push(pkg.exports[0].clone());
        for (export, red) in pkg.exports.iter_mut().zip([16, 32]) {
            export.serial_offset = data.len() as i64;
            data.extend([0, 5, 0, 6, 0, 1, 0].into_iter().flat_map(i32::to_le_bytes));
            data.push(2); // BGRA8
            data.extend([0; 24]); // None and empty source art
            data.extend([1, 0, 4, 4, -1].into_iter().flat_map(i32::to_le_bytes));
            data.extend([212, 128, red, 255]);
            data.extend(1_i32.to_le_bytes().repeat(2));
            export.serial_size = data.len() as i64 - export.serial_offset;
        }
        let mut imported = pkg.imports[0].clone();
        imported.object_name = "Panel_N".into();
        pkg.imports.push(imported);
        let raw = -(pkg.imports.len() as i32);
        assert!(ue3_local_texture(&pkg, &data, raw).is_none());
        assert!(ue3_normal_map(&pkg, &data, raw).is_none());
        assert_eq!(
            ue3_local_texture(&pkg, &data, 1)
                .unwrap()
                .base()
                .unwrap()
                .pixels[0],
            16
        );
        let normal = ue3_normal_map(&pkg, &data, 2).unwrap();
        assert_eq!(normal.base().unwrap().pixels, [32, 127, 212, 255]);
    }

    #[test]
    fn ue3_local_unlit_material_keeps_distinct_glow_and_hdr_tint() {
        let mut info = ue3::material::Ue3MaterialInfo {
            unlit: true,
            diffuse_ref: Some(1),
            emissive_ref: Some(2),
            emissive_color: Some([2.0, 0.5, 0.25]),
            ..Default::default()
        };
        let mut material = IrMaterial::new("Sign");
        let glow = apply_ue3_local_material(&mut material, &info, Some(1), true, |reference| {
            assert_eq!(reference, 2);
            let mut texture = IrTexture::new("SignMask");
            texture
                .push_mip(crate::ir::IrTextureMip::new(1, 1, vec![120, 20, 30, 255]).unwrap())
                .unwrap();
            Some(texture)
        })
        .unwrap();
        assert!(material.unlit);
        assert_eq!(material.emissive_map.as_deref(), Some("SignMask_Glow"));
        assert_eq!(material.emissive_color, [2.0, 0.5, 0.25, 1.0]);
        assert_eq!(glow.base().unwrap().pixels, [120, 120, 120, 255]);

        for diffuse_ref in [Some(2), None] {
            info.diffuse_ref = diffuse_ref;
            let mut material = IrMaterial::new("Sign");
            let glow = apply_ue3_local_material(&mut material, &info, Some(2), true, |_| {
                panic!("the base image should be used only once")
            });
            assert!(glow.is_none());
            assert!(material.emissive_map.is_none());
            assert_eq!(material.base_color_tint, [2.0, 0.5, 0.25, 1.0]);
            assert_eq!(material.emissive_color, [0.0, 0.0, 0.0, 1.0]);
        }
    }

    #[test]
    fn golem_attachment_keeps_resolved_material_settings() {
        use crate::ir::material::BlendMode;
        let mut material = IrMaterial::new("FinalBlend");
        material.blend_mode = BlendMode::Masked;
        material.two_sided = true;
        material.alpha_cutoff = 64.0 / 255.0;
        let attached =
            golem_attachment_material(Some(&material), &IrTexture::new("Part"), "Gun", 0);
        assert_eq!(attached.blend_mode, BlendMode::Masked);
        assert!(attached.two_sided);
        assert_eq!(attached.alpha_cutoff, material.alpha_cutoff);
    }

    #[test]
    fn top_package_rejects_cyclic_imports() {
        let mut pkg = Package::parse(&crate::package::build_minimal_ue1_package()).unwrap();
        assert_eq!(top_package(&pkg, 0).as_deref(), Some("Core"));
        pkg.imports[0].outer = ObjectRef::Import(0);
        assert_eq!(top_package(&pkg, 0), None);
    }

    #[test]
    fn uc2_closure_skips_external_xpr_keys_and_reports_the_loss() {
        let fixture =
            crate::package::fixtures::minimal_compact_package(128, false, "SkeletalMesh", "Weapon");
        let mut pkg = Package::parse(&fixture).unwrap();
        pkg.header.version = 151;
        pkg.header.licensee_version = 1;

        let mut animation_class = pkg.imports[0].clone();
        animation_class.object_name = "MeshAnimation".into();
        pkg.imports.push(animation_class);

        let end_properties = [1, 0, 0, 0, 0];
        let mut data = end_properties.to_vec();
        data.extend([0; 40]); // Bounds and sphere.
        data.extend(2_i32.to_le_bytes()); // ULodMesh version.
        data.extend([0; 100]); // Empty mesh header and reference bones.
        data.extend(2_i32.to_le_bytes()); // MeshAnimation export reference.
        data.extend([0; 88]); // Empty LOD and base arrays, plus AuthKey.
        let animation_offset = data.len();
        data.extend(end_properties);
        // Animation version, reference bone count, declared key bytes, external flag.
        data.extend([0_i32, 0, 16, 1].into_iter().flat_map(i32::to_le_bytes));

        pkg.exports[0].serial_size = animation_offset as i64;
        let mut animation = pkg.exports[0].clone();
        animation.class = ObjectRef::Import(1);
        animation.object_name = "WeaponMoves".into();
        animation.serial_offset = animation_offset as i64;
        animation.serial_size = (data.len() - animation_offset) as i64;
        pkg.exports.push(animation);

        let source = CharacterSource::Ue2Package {
            path: "Weapons.ukx".into(),
            package_name: "Weapons".into(),
            object_name: None,
        };
        let closure = load_ue2_closure(source.clone(), &pkg, &data, None, &[]).unwrap();
        assert_eq!(closure.character.mesh.name, "Weapon");
        assert!(closure.character.animations.is_empty());
        assert_eq!(
            closure.report.dropped,
            ["Skipped WeaponMoves: animation keys are stored in an Xbox .xpr file"]
        );

        pkg.exports[1].serial_size -= 4; // Truncate the external flag.
        assert!(matches!(
            load_ue2_closure(source.clone(), &pkg, &data, None, &[]),
            Err(ParseError::UnexpectedEof { .. })
        ));
        pkg.exports[1].serial_size += 4;

        // Corrupt companion bundle should degrade gracefully with a loss note instead of aborting.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!(
            "unrealizer-char-xpr-test-{}-{nanos}",
            std::process::id()
        ));
        let anims = temp_root.join("XboxAnimations");
        let textures = temp_root.join("XboxTextures");
        std::fs::create_dir_all(&anims).unwrap();
        std::fs::create_dir_all(&textures).unwrap();
        std::fs::write(textures.join("WeaponMoves_a_uma.xpr"), b"NOPE0123456789").unwrap();
        pkg.source_dir = Some(anims);
        let closure = load_ue2_closure(source, &pkg, &data, None, &[]).unwrap();
        let _ = std::fs::remove_dir_all(&temp_root);
        assert_eq!(closure.character.mesh.name, "Weapon");
        assert!(closure.character.animations.is_empty());
        assert_eq!(closure.report.dropped.len(), 1);
        assert!(
            closure.report.dropped[0].contains("could not be read"),
            "unexpected loss note: {:?}",
            closure.report.dropped
        );
    }

    #[test]
    fn numbered_skin_matches_cow_nali_and_warrior() {
        let cow = [
            "T_cow_0",
            "T_cow_1",
            "T_cow_2",
            "T_cow_3",
            "WarCow",
            "AtomicCow",
        ];
        let got = match_numbered_skin(&cow, &[1, 1, 2]);
        assert_eq!(got, vec![Some(1), Some(1), Some(2)]);

        let nali = ["T_Nali_0", "T_Nali_1", "Priest", "Ouboudah"];
        assert_eq!(match_numbered_skin(&nali, &[0, 0]), vec![Some(0), Some(0)]);

        let skm = [
            "PitF1",
            "warr1",
            "warr2",
            "warr3T_0",
            "warr3T_1",
            "warr3Face",
            "MekS1",
        ];
        let got = match_numbered_skin(&skm, &[1, 2, 3]);
        assert_eq!(got, vec![Some(1), Some(2), Some(3)]);
    }

    #[test]
    fn numbered_skin_without_digits_matches_nothing() {
        assert_eq!(match_numbered_skin(&["Priest", "WarCow"], &[0]), vec![None]);
    }

    #[test]
    fn closure_at_prefers_export_index_on_duplicate_names() {
        let bytes = crate::package::fixtures::minimal_ue3_package(575, "SkeletalMesh", "Dup");
        let mut pkg = Package::parse(&bytes).unwrap();
        let mut second = pkg.exports[0].clone();
        second.outer = ObjectRef::Export(99);
        pkg.exports[0].serial_offset = 99999;
        pkg.exports[0].serial_size = 8;
        second.serial_offset = 88888;
        second.serial_size = 8;
        pkg.exports.push(second);
        let src = CharacterSource::Ue3Package {
            path: "Dups.upk".into(),
            package_name: "Dups".into(),
            object_name: Some("Dup".into()),
        };
        let err_ue3 = load_ue3_closure_at(src.clone(), &pkg, &bytes, Some("Dup"), Some(1))
            .unwrap_err()
            .to_string();
        assert!(err_ue3.contains("88888"), "ue3 err: {err_ue3}");

        // UE2 path (non-early-UE3 version) also honors export_index.
        pkg.header.version = 128;
        let err_ue2 = load_ue2_closure_at(
            CharacterSource::Ue2Package {
                path: "Dups.ukx".into(),
                package_name: "Dups".into(),
                object_name: Some("Dup".into()),
            },
            &pkg,
            &bytes,
            Some("Dup"),
            Some(1),
            &[],
        )
        .unwrap_err()
        .to_string();
        assert!(err_ue2.contains("88888"), "ue2 err: {err_ue2}");
    }

    #[test]
    fn utx_lookup_ignores_case() {
        let dir = std::env::temp_dir().join(format!("unrealizer-utx-ci-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("TCowMeshSkins.UTX"), b"x").unwrap();
        let found = find_utx_ci(std::slice::from_ref(&dir), "tcowmeshskins");
        std::fs::remove_dir_all(&dir).ok();
        assert!(found.is_some());
        assert!(find_utx_ci(&[], "tcowmeshskins").is_none());
    }

    #[test]
    fn resolve_texture_prefers_procedural_source_over_wrapper_pixels() {
        // Start from a valid UE1 v69 P8 texture package (`RealBase`, pixel=200),
        // then append a WetTexture (`PoolWet`, dummy pixel=0, SourceTexture -> RealBase)
        // and an IceTexture (`FrostGlass`, dummy pixel=0, GlassTexture -> RealBase).
        let mut data = p8_package("RealBase", 200);
        let mut pkg = Package::parse(&data).unwrap();
        let base_export = pkg.exports[0].clone();
        let base_mip = data[base_export.serial_offset as usize + 1..].to_vec(); // after `None` byte

        let add_name = |p: &mut Package, s: &str| -> u8 {
            let idx = p.names.len() as u8;
            p.names.push(crate::package::NameTableEntry {
                name: s.to_string(),
                ..p.names[0].clone()
            });
            idx
        };
        let src_prop_name = add_name(&mut pkg, "SourceTexture");
        let glass_prop_name = add_name(&mut pkg, "GlassTexture");

        let add_class = |p: &mut Package, cls: &str| -> ObjectRef {
            let idx = p.imports.len() as u32;
            p.imports.push(crate::package::ImportEntry {
                class_package: "Core".into(),
                class_name: "Class".into(),
                outer: ObjectRef::Null,
                object_name: cls.into(),
            });
            ObjectRef::Import(idx)
        };
        let wet_cls = add_class(&mut pkg, "WetTexture");
        let ice_cls = add_class(&mut pkg, "IceTexture");

        let mut push_wrapper =
            |cls: ObjectRef, name: &str, prop_name_idx: u8, target_ref: u8, px: u8| {
                let off = data.len() as i64;
                // ObjectProperty (type=5, size=0 -> 1 byte) pointing to 1-based export `target_ref`
                data.extend([prop_name_idx, 5, target_ref]);
                // `None` terminator (name index 0) + dummy P8 mip
                data.push(0);
                let mut dummy_mip = base_mip.clone();
                dummy_mip[6] = px;
                data.extend_from_slice(&dummy_mip);
                let mut exp = base_export.clone();
                exp.class = cls;
                exp.object_name = name.into();
                exp.serial_offset = off;
                exp.serial_size = data.len() as i64 - off;
                pkg.exports.push(exp);
            };
        // Export 2: PoolWet -> RealBase (1)
        push_wrapper(wet_cls, "PoolWet", src_prop_name, 1, 0);
        // Export 3: FrostGlass -> RealBase (1)
        push_wrapper(ice_cls, "FrostGlass", glass_prop_name, 1, 0);
        // Export 4: ChainedWet -> FrostGlass (3) -> RealBase (1)
        push_wrapper(wet_cls, "ChainedWet", src_prop_name, 3, 0);
        // Exports 5 & 6: CycleA (5) <-> CycleB (6), must terminate and fall back cleanly
        push_wrapper(wet_cls, "CycleA", src_prop_name, 6, 42);
        push_wrapper(wet_cls, "CycleB", src_prop_name, 5, 43);

        let wet = resolve_texture("PoolWet", &pkg, &data, &[]).expect("wet resolves SourceTexture");
        assert_eq!(wet.name, "RealBase");
        assert_eq!(wet.base().unwrap().pixels[0], 200);

        let ice =
            resolve_texture("FrostGlass", &pkg, &data, &[]).expect("ice resolves GlassTexture");
        assert_eq!(ice.name, "RealBase");
        assert_eq!(ice.base().unwrap().pixels[0], 200);

        let chained =
            resolve_texture("ChainedWet", &pkg, &data, &[]).expect("follows 2-hop wrapper chain");
        assert_eq!(chained.name, "RealBase");
        assert_eq!(chained.base().unwrap().pixels[0], 200);

        let cyclic =
            resolve_texture("CycleA", &pkg, &data, &[]).expect("cycle breaks and falls back");
        assert_eq!(cyclic.name, "CycleA");
        assert_eq!(cyclic.base().unwrap().pixels[0], 42);

        // Package precedence: a plain `Texture` in the primary package must NOT
        // be hijacked by a same-named `WetTexture` in an extra skin package.
        let primary_data = p8_package("PoolWet", 111);
        let primary_pkg = Package::parse(&primary_data).unwrap();
        let kept = resolve_texture("PoolWet", &primary_pkg, &primary_data, &[(&pkg, &data)])
            .expect("primary plain texture wins");
        assert_eq!(kept.name, "PoolWet");
        assert_eq!(kept.base().unwrap().pixels[0], 111);

        // IceTexture with broken/unresolved SourceTexture falls back to GlassTexture.
        let _missing_imp = add_class(&mut pkg, "MissingTex");
        let missing_ref = 0x80u8 | (pkg.imports.len() as u8);
        let off = data.len() as i64;
        // SourceTexture -> missing import (compact negative ref), GlassTexture -> Export 1 (`RealBase`)
        data.extend([src_prop_name, 5, missing_ref, glass_prop_name, 5, 1, 0]);
        let mut dummy_mip = base_mip.clone();
        dummy_mip[6] = 0;
        data.extend_from_slice(&dummy_mip);
        let mut exp = base_export.clone();
        exp.class = ice_cls;
        exp.object_name = "BrokenSrcIce".into();
        exp.serial_offset = off;
        exp.serial_size = data.len() as i64 - off;
        pkg.exports.push(exp);
        let fallback_ice = resolve_texture("BrokenSrcIce", &pkg, &data, &[])
            .expect("ice falls back to GlassTexture when SourceTexture fails");
        assert_eq!(fallback_ice.name, "RealBase");
        assert_eq!(fallback_ice.base().unwrap().pixels[0], 200);

        // An external ObjectRef::Import("RealBase") must NOT resolve to the
        // local `RealBase` inside the importing package when an external package
        // provides `RealBase` (or must fall through to GlassTexture if none).
        let _ext_imp = add_class(&mut pkg, "RealBase");
        let ext_imp_ref = 0x80u8 | (pkg.imports.len() as u8);
        let off = data.len() as i64;
        data.extend([src_prop_name, 5, ext_imp_ref, 0]);
        let mut dummy_mip = base_mip.clone();
        dummy_mip[6] = 77;
        data.extend_from_slice(&dummy_mip);
        let mut exp = base_export.clone();
        exp.class = wet_cls;
        exp.object_name = "ExtImportWet".into();
        exp.serial_offset = off;
        exp.serial_size = data.len() as i64 - off;
        pkg.exports.push(exp);

        let ext_data = p8_package("RealBase", 155);
        let ext_pkg = Package::parse(&ext_data).unwrap();
        let from_ext = resolve_texture("ExtImportWet", &pkg, &data, &[(&ext_pkg, &ext_data)])
            .expect("import resolves from external package, not local");
        assert_eq!(from_ext.base().unwrap().pixels[0], 155);

        // Nested wrapper with missing source and valid stored pixels falls back
        // to its own pixels rather than failing its parent wrapper.
        let nested_idx = pkg.exports.len() as u8; // 1-based ref to ExtImportWet
        let off2 = data.len() as i64;
        data.extend([src_prop_name, 5, nested_idx, 0]);
        let mut outer_mip = base_mip.clone();
        outer_mip[6] = 0;
        data.extend_from_slice(&outer_mip);
        let mut exp2 = base_export.clone();
        exp2.class = wet_cls;
        exp2.object_name = "OuterToNestedMissing".into();
        exp2.serial_offset = off2;
        exp2.serial_size = data.len() as i64 - off2;
        pkg.exports.push(exp2);
        let nested_own = resolve_texture("OuterToNestedMissing", &pkg, &data, &[])
            .expect("nested wrapper with missing import falls back to own pixels");
        assert_eq!(nested_own.name, "ExtImportWet");
        assert_eq!(nested_own.base().unwrap().pixels[0], 77);
    }
}
