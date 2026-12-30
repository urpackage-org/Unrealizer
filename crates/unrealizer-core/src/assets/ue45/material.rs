// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Cooked UE4/UE5 `Material` and `MaterialInstanceConstant` resolution.
//!
//! Resolves material parameter chains (`Parent` -> parent `MaterialInstance*` ->
//! base `Material`), extracts PBR scalar/vector/blend overrides, locates texture
//! packages (parameter arrays, `CachedExpressionData`, sibling material
//! expression exports, and `Texture2D` imports), and decodes diffuse, normal and
//! emissive maps into IR for glTF export.

use std::collections::{HashMap, HashSet};

use super::props::{skip_class_serialization_control, Ctx, Prop, Props};
use crate::archive::LoadedPackage;
use crate::assets::common::export_class_name;
use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};
use crate::ir::material::{BlendMode, IrMaterial};
use crate::ir::{IrSkeletalMesh, IrTexture};
use crate::package::{ExportEntry, ObjectRef, Package};

const MAX_PARENT_DEPTH: usize = 16;

#[derive(Debug, Clone)]
pub struct ResolvedMaterial {
    pub material: IrMaterial,
    pub diffuse_package: Option<String>,
    pub normal_package: Option<String>,
    pub roughness_package: Option<String>,
    pub emissive_package: Option<String>,
    pub mask_package: Option<String>,
    pub(crate) diffuse_object: Option<String>,
    pub(crate) normal_object: Option<String>,
    pub(crate) emissive_object: Option<String>,
    /// Unreadable properties: the textures are a guess.
    pub(crate) props_warning: Option<String>,
}

#[derive(Debug, Default)]
pub struct ResolvedMeshMaterials {
    pub materials: Vec<IrMaterial>,
    pub diffuse_textures: Vec<Option<IrTexture>>,
    pub normal_textures: Vec<Option<IrTexture>>,
    pub emissive_textures: Vec<Option<IrTexture>>,
    pub warnings: Vec<String>,
}

/// Shared cache across meshes in a map or batch export so repeated material
/// instances and `Texture2D` assets are loaded and BC-decoded only once.
#[derive(Default)]
pub struct MaterialCache {
    materials: HashMap<(String, String), ResolvedMaterial>,
    diffuse_textures: HashMap<(String, String), Option<IrTexture>>,
    normal_textures: HashMap<(String, String), Option<IrTexture>>,
    emissive_textures: HashMap<(String, String), Option<IrTexture>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TexRole {
    Diffuse,
    Normal,
    Roughness,
    Metallic,
    PackedOrm,
    Ao,
    Emissive,
    Mask,
    Unknown,
}

#[derive(Debug, Clone)]
struct TexCandidate {
    package: String,
    object: String,
    param_name: Option<String>,
    role_hint: Option<TexRole>,
}

/// Resolves an `ObjectRef` to `(package_path, object_name)`:
/// - `Import(i)` walks the outer chain to its root `/Game/...` or `/Engine/...`
///   `Package` import and returns `(outer_package_path, imp.object_name)`.
/// - `Export(i)` returns `("", export.object_name)`.
pub fn resolve_object_package_path(pkg: &Package, obj: ObjectRef) -> Option<(String, String)> {
    match obj {
        ObjectRef::Null => None,
        ObjectRef::Export(i) => pkg
            .exports
            .get(i as usize)
            .map(|e| (String::new(), e.object_name.clone())),
        ObjectRef::Import(i) => {
            let imp = pkg.imports.get(i as usize)?;
            let mut outer = imp.outer;
            let mut top = None;
            for _ in 0..MAX_PARENT_DEPTH {
                match outer {
                    ObjectRef::Import(o) => {
                        let e = pkg.imports.get(o as usize)?;
                        top = Some(e.object_name.clone());
                        outer = e.outer;
                    }
                    _ => break,
                }
            }
            Some((top?, imp.object_name.clone()))
        }
    }
}

/// Reads and resolves one `Material` or `MaterialInstance*` export, walking its
/// `Parent` chain up to [`MAX_PARENT_DEPTH`] hops with cycle detection.
pub fn read_material<F>(
    loaded: &LoadedPackage,
    export_name: Option<&str>,
    load_pkg: &mut F,
) -> Result<ResolvedMaterial>
where
    F: FnMut(&str) -> Result<LoadedPackage>,
{
    type MaterialChainEntry = (
        String,
        Props,
        Vec<TexCandidate>,
        Vec<(String, [f32; 4])>,
        bool,
    );
    let mut visited: HashSet<(String, String)> = HashSet::new();
    let mut chain: Vec<MaterialChainEntry> = Vec::new();
    let mut owned_packages: Vec<LoadedPackage> = Vec::new();

    // First hop uses the caller's `&LoadedPackage`; parents are owned in `owned_packages`.
    let mut current_name = export_name.map(str::to_string);
    let mut next_parent: Option<(String, String)> = None;
    let mut parent_warning: Option<String> = None;
    let mut props_warning: Option<String> = None;

    for depth in 0..MAX_PARENT_DEPTH {
        let pkg_ref: &LoadedPackage = if depth == 0 {
            loaded
        } else {
            let (pkg_path, obj_name) = next_parent.take().unwrap();
            let key = (pkg_path.to_ascii_lowercase(), obj_name.to_ascii_lowercase());
            if !visited.insert(key) {
                break;
            }
            if pkg_path.is_empty() {
                current_name = Some(obj_name);
                owned_packages.last().unwrap_or(loaded)
            } else {
                match load_pkg(&pkg_path) {
                    Ok(p) => {
                        current_name = Some(obj_name);
                        owned_packages.push(p);
                        owned_packages.last().unwrap()
                    }
                    Err(e) => {
                        parent_warning = Some(format!("parent material {pkg_path}: {e}"));
                        break;
                    }
                }
            }
        };

        let export = match find_material_export(&pkg_ref.package, current_name.as_deref()) {
            Ok(e) => e,
            Err(e) => {
                if depth == 0 {
                    return Err(e);
                }
                parent_warning = Some(format!("parent export: {e}"));
                break;
            }
        };
        if depth == 0 {
            let normalized = pkg_ref
                .path
                .strip_suffix(".uasset")
                .or_else(|| pkg_ref.path.strip_suffix(".umap"))
                .unwrap_or(&pkg_ref.path);
            visited.insert((
                normalized.to_ascii_lowercase(),
                export.object_name.to_ascii_lowercase(),
            ));
        }

        let class = export_class_name(&pkg_ref.package, export);
        let props = read_export_props(pkg_ref, export, &class).unwrap_or_else(|err| {
            props_warning = Some(format!("material {} properties: {err}", export.object_name));
            Props::default()
        });
        let is_base = !class.contains("Instance");

        let mut candidates = collect_instance_textures(&pkg_ref.package, &props);
        let base_vectors = if is_base {
            candidates.extend(collect_base_material_textures(pkg_ref, export, &props));
            collect_base_material_vector_params(pkg_ref, export, &props)
        } else {
            Vec::new()
        };
        let parent_ref = props
            .get("Parent")
            .and_then(Prop::as_object)
            .map(ObjectRef::from_raw)
            .and_then(|r| resolve_object_package_path(&pkg_ref.package, r));

        chain.push((
            export.object_name.clone(),
            props,
            candidates,
            base_vectors,
            is_base,
        ));

        match parent_ref {
            Some((p_pkg, p_obj)) => {
                next_parent = Some((p_pkg, p_obj));
            }
            None => break,
        }
    }

    let root_name = chain
        .first()
        .map(|(n, _, _, _, _)| n.clone())
        .unwrap_or_else(|| "Material".to_string());
    let mut mat = IrMaterial::new(root_name.clone());
    mat.source_name = root_name;
    for w in parent_warning.iter().chain(&props_warning) {
        mat.note(w);
    }
    let mut out = ResolvedMaterial {
        material: mat,
        diffuse_package: None,
        normal_package: None,
        roughness_package: None,
        emissive_package: None,
        mask_package: None,
        diffuse_object: None,
        normal_object: None,
        emissive_object: None,
        props_warning,
    };

    // Apply scalar/vector/blend settings parent-first so child overrides win.
    for (_name, props, _candidates, base_vectors, is_base) in chain.iter().rev() {
        apply_blend_and_two_sided(&mut out.material, props, *is_base);
        for (vname, vcolor) in base_vectors {
            apply_named_vector_param(&mut out.material, vname, *vcolor);
        }
        apply_scalar_and_vector_params(&mut out.material, props);
    }

    // Build parameter-name -> role map from base Material wiring so instance overrides
    // with custom parameter names (e.g. "BaseTexture", "Layer1") map to the right slot.
    let mut base_param_roles: HashMap<String, TexRole> = HashMap::new();
    for (_name, _props, candidates, _base_vectors, _is_base) in chain.iter().rev() {
        for cand in candidates {
            if let (Some(pname), Some(hint)) = (&cand.param_name, cand.role_hint) {
                base_param_roles.insert(pname.to_ascii_lowercase(), hint);
            }
        }
    }

    // Apply texture candidates child-first because `assign_role` keeps the first match.
    let mut fallback_candidates: Vec<(TexCandidate, usize)> = Vec::new();
    for (depth, (_name, _props, candidates, _base_vectors, _is_base)) in chain.iter().enumerate() {
        for cand in candidates {
            let role = cand
                .role_hint
                .or_else(|| {
                    cand.param_name
                        .as_deref()
                        .and_then(|n| base_param_roles.get(&n.to_ascii_lowercase()).copied())
                })
                .unwrap_or_else(|| classify_texture_role(cand.param_name.as_deref(), &cand.object));
            assign_role(&mut out, cand, role);
            if role == TexRole::Unknown {
                fallback_candidates.push((cand.clone(), depth));
            }
        }
    }

    if out.diffuse_package.is_none() {
        // Fallback: closest non-engine texture candidate that doesn't look like utility noise.
        if let Some((cand, _)) = fallback_candidates
            .iter()
            .filter(|(c, _)| !is_utility_texture(&c.package, &c.object))
            .min_by_key(|(_, depth)| *depth)
            .or_else(|| fallback_candidates.first())
        {
            assign_role(&mut out, cand, TexRole::Diffuse);
        }
    }

    if let Some(name) = out
        .diffuse_object
        .clone()
        .or_else(|| out.diffuse_package.as_deref().map(package_stem))
    {
        out.material.base_color_map = Some(name);
    } else {
        out.material.note("no diffuse texture resolved");
    }
    if let Some(name) = out
        .normal_object
        .clone()
        .or_else(|| out.normal_package.as_deref().map(package_stem))
    {
        out.material.normal_map = Some(name);
    }

    Ok(out)
}

/// Resolves every material slot on `mesh` against `mesh_pkg` and `load_pkg`,
/// decoding diffuse, normal and emissive `Texture2D` assets into `IrTexture`.
pub fn resolve_mesh_materials<F>(
    mesh_pkg: &LoadedPackage,
    mesh: &IrSkeletalMesh,
    load_pkg: &mut F,
) -> ResolvedMeshMaterials
where
    F: FnMut(&str) -> Result<LoadedPackage>,
{
    let mut cache = MaterialCache::default();
    resolve_mesh_materials_cached(mesh_pkg, mesh, &mut cache, load_pkg)
}

/// Same as [`resolve_mesh_materials`], reusing `cache` across multiple meshes.
pub fn resolve_mesh_materials_cached<F>(
    mesh_pkg: &LoadedPackage,
    mesh: &IrSkeletalMesh,
    cache: &mut MaterialCache,
    load_pkg: &mut F,
) -> ResolvedMeshMaterials
where
    F: FnMut(&str) -> Result<LoadedPackage>,
{
    let mut out = ResolvedMeshMaterials {
        materials: Vec::with_capacity(mesh.materials.len()),
        diffuse_textures: Vec::with_capacity(mesh.materials.len()),
        normal_textures: Vec::with_capacity(mesh.materials.len()),
        emissive_textures: Vec::with_capacity(mesh.materials.len()),
        warnings: Vec::new(),
    };

    for (slot_idx, slot) in mesh.materials.iter().enumerate() {
        let obj_ref = ObjectRef::from_raw(slot.texture_ref);
        let Some((mat_pkg_path, mat_obj_name)) =
            resolve_object_package_path(&mesh_pkg.package, obj_ref)
                .or_else(|| mesh_pkg.slot_materials.get(slot_idx).cloned().flatten())
        else {
            out.materials.push(default_slot_material(slot_idx));
            out.diffuse_textures.push(None);
            out.normal_textures.push(None);
            out.emissive_textures.push(None);
            continue;
        };

        let mat_key = (
            if mat_pkg_path.is_empty() {
                mesh_pkg.path.to_ascii_lowercase()
            } else {
                mat_pkg_path.to_ascii_lowercase()
            },
            mat_obj_name.to_ascii_lowercase(),
        );
        let resolved = if let Some(cached) = cache.materials.get(&mat_key) {
            cached.clone()
        } else {
            let loaded_mat = if mat_pkg_path.is_empty() {
                read_material(mesh_pkg, Some(&mat_obj_name), load_pkg)
            } else {
                match load_pkg(&mat_pkg_path) {
                    Ok(p) => read_material(&p, Some(&mat_obj_name), load_pkg),
                    Err(e) => Err(e),
                }
            };
            match loaded_mat {
                Ok(rm) => {
                    out.warnings.extend(rm.props_warning.clone());
                    cache.materials.insert(mat_key, rm.clone());
                    rm
                }
                Err(e) => {
                    out.warnings
                        .push(format!("slot {slot_idx} ({mat_obj_name}): {e}"));
                    let mut fallback = IrMaterial::new(mat_obj_name);
                    fallback.note("material could not be loaded");
                    out.materials.push(fallback);
                    out.diffuse_textures.push(None);
                    out.normal_textures.push(None);
                    out.emissive_textures.push(None);
                    continue;
                }
            }
        };

        append_resolved_slot(&resolved, cache, load_pkg, &mut out);
    }
    out
}

/// Resolve the texture channels of a standalone material selected for a mesh slot.
pub fn resolve_material_slot<F>(
    loaded: &LoadedPackage,
    export_name: Option<&str>,
    load_pkg: &mut F,
) -> Result<ResolvedMeshMaterials>
where
    F: FnMut(&str) -> Result<LoadedPackage>,
{
    let resolved = read_material(loaded, export_name, load_pkg)?;
    let mut out = ResolvedMeshMaterials::default();
    out.warnings.extend(resolved.props_warning.clone());
    append_resolved_slot(&resolved, &mut MaterialCache::default(), load_pkg, &mut out);
    Ok(out)
}

fn append_resolved_slot<F>(
    resolved: &ResolvedMaterial,
    cache: &mut MaterialCache,
    load_pkg: &mut F,
    out: &mut ResolvedMeshMaterials,
) where
    F: FnMut(&str) -> Result<LoadedPackage>,
{
    let mut ir_mat = resolved.material.clone();
    let mut diff_tex = load_decoded_texture(
        resolved.diffuse_package.as_deref(),
        resolved.diffuse_object.as_deref(),
        &mut cache.diffuse_textures,
        load_pkg,
        &mut out.warnings,
        false,
    );
    if let Some(t) = &diff_tex {
        ir_mat.base_color_map = Some(t.name.clone());
    } else if resolved.diffuse_package.is_some() {
        ir_mat.base_color_map = None;
    }

    let norm_tex = load_decoded_texture(
        resolved.normal_package.as_deref(),
        resolved.normal_object.as_deref(),
        &mut cache.normal_textures,
        load_pkg,
        &mut out.warnings,
        true,
    );
    if let Some(t) = &norm_tex {
        ir_mat.normal_map = Some(t.name.clone());
    } else if resolved.normal_package.is_some() {
        ir_mat.normal_map = None;
    }

    let mut emis_tex = load_decoded_texture(
        resolved.emissive_package.as_deref(),
        resolved.emissive_object.as_deref(),
        &mut cache.emissive_textures,
        load_pkg,
        &mut out.warnings,
        false,
    );
    if let Some(t) = &emis_tex {
        // The sibling fallback can pick the same image for both channels.
        // One unlit sign needs a visible base in inspection mode, but adding
        // the image again in lit mode would double its brightness.
        let same_source = resolved
            .diffuse_package
            .as_deref()
            .zip(resolved.emissive_package.as_deref())
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
            && diff_tex
                .as_ref()
                .is_some_and(|base| base.name.eq_ignore_ascii_case(&t.name));
        let default_white = resolved.diffuse_package.is_none()
            && resolved.diffuse_object.is_none()
            && resolved.material.base_color_map.is_none()
            && ir_mat.base_color_tint[..3] == [1.0; 3];
        if ir_mat.unlit
            && ir_mat.blend_mode != BlendMode::Modulate
            && (same_source || default_white)
        {
            ir_mat.base_color_map = Some(t.name.clone());
            if ir_mat.emissive_color[..3] != [0.0; 3] {
                ir_mat.base_color_tint[..3].copy_from_slice(&ir_mat.emissive_color[..3]);
                ir_mat.emissive_color[..3].fill(0.0);
            }
            diff_tex = emis_tex.take();
            ir_mat.emissive_map = None;
        } else {
            ir_mat.emissive_map = Some(t.name.clone());
        }
    } else if resolved.emissive_package.is_some() {
        // Without its mask, the tint would light up the entire surface.
        ir_mat.emissive_map = None;
        ir_mat.emissive_color[..3].fill(0.0);
    }

    out.materials.push(ir_mat);
    out.diffuse_textures.push(diff_tex);
    out.normal_textures.push(norm_tex);
    out.emissive_textures.push(emis_tex);
}

/// Levels larger than this are not searched for a mesh's materials.
const LEVEL_SEARCH_MAX_BYTES: u64 = 512 << 20;
/// Total level bytes one search may read.
const LEVEL_SEARCH_BUDGET: u64 = 2 << 30;

/// The materials a level gives skeletal mesh package `lp`, per slot, when
/// the mesh names none itself: cinematic meshes are saved with empty slots
/// and get their materials from the `OverrideMaterials` of the level's
/// `SkeletalMeshComponent`. Empty when the mesh has materials or no level in
/// `game` places it.
pub fn level_slot_materials(
    game: &crate::archive::GameFiles,
    lp: &LoadedPackage,
) -> Vec<Option<(String, String)>> {
    let pkg = &lp.package;
    let is_mesh = pkg
        .exports
        .iter()
        .any(|e| export_class_name(pkg, e) == "SkeletalMesh");
    let names_material = pkg
        .imports
        .iter()
        .any(|i| i.class_name.starts_with("Material"));
    let Some(mesh_path) = game_object_path(&lp.path) else {
        return Vec::new();
    };
    if !is_mesh || names_material {
        return Vec::new();
    }
    let needle = mesh_path.to_ascii_lowercase();
    let mut budget = LEVEL_SEARCH_BUDGET;
    let maps: Vec<(String, u64)> = game
        .entries()
        .filter(|e| e.path.to_ascii_lowercase().ends_with(".umap"))
        .map(|e| (e.path.clone(), e.size))
        .collect();
    for (path, size) in maps {
        if size > LEVEL_SEARCH_MAX_BYTES || size > budget {
            continue;
        }
        budget -= size;
        // The level's name table spells out every package it imports.
        let Ok(raw) = game.read(&path) else { continue };
        if !contains_package_path(&raw, &needle) {
            continue;
        }
        drop(raw);
        let Ok(level) = game.load_package(&path) else {
            continue;
        };
        for e in &level.package.exports {
            let class = export_class_name(&level.package, e);
            if class != "SkeletalMeshComponent" {
                continue;
            }
            let Ok(props) = read_export_props(&level, e, &class) else {
                continue;
            };
            let overrides = component_materials(&level, &props, &mesh_path);
            if overrides.iter().any(Option::is_some) {
                return overrides;
            }
        }
    }
    Vec::new()
}

fn component_materials(
    level: &LoadedPackage,
    props: &Props,
    mesh_path: &str,
) -> Vec<Option<(String, String)>> {
    let uses_mesh = super::level::skeletal_mesh_ref(props)
        .and_then(|o| resolve_object_package_path(&level.package, ObjectRef::from_raw(o)))
        .is_some_and(|(p, _)| p.eq_ignore_ascii_case(mesh_path));
    if !uses_mesh {
        return Vec::new();
    }
    props
        .get("OverrideMaterials")
        .map(Prop::as_array)
        .unwrap_or(&[])
        .iter()
        .map(|p| {
            let (path, name) =
                resolve_object_package_path(&level.package, ObjectRef::from_raw(p.as_object()?))?;
            Some((
                if path.is_empty() {
                    level.path.clone()
                } else {
                    path
                },
                name,
            ))
        })
        .collect()
}

/// `/Game/...` object path of an in-archive package path
/// (`<Project>/Content/A/B.uasset` -> `/Game/A/B`).
fn game_object_path(archive_path: &str) -> Option<String> {
    let lower = archive_path.to_ascii_lowercase();
    let at = lower.find("/content/")?;
    if lower.starts_with("engine/") {
        return None;
    }
    let rest = &archive_path[at + "/content/".len()..];
    let rest = rest.rsplit_once('.').map_or(rest, |(stem, _)| stem);
    Some(format!("/Game/{rest}"))
}

fn contains_package_path(raw: &[u8], lower: &str) -> bool {
    // Only non-ASCII names are stored as UTF-16.
    contains_ignore_case(raw, lower.as_bytes())
        || !lower.is_ascii() && {
            let wide: Vec<_> = lower.encode_utf16().flat_map(u16::to_le_bytes).collect();
            contains_ignore_case(raw, &wide)
        }
}

/// Whether `haystack` holds `needle` (already lower case), ignoring ASCII case.
fn contains_ignore_case(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|w| w[0].to_ascii_lowercase() == needle[0] && w.eq_ignore_ascii_case(needle))
}

fn load_decoded_texture<F>(
    pkg_path: Option<&str>,
    obj_name: Option<&str>,
    cache: &mut HashMap<(String, String), Option<IrTexture>>,
    load_pkg: &mut F,
    warnings: &mut Vec<String>,
    as_gltf_normal: bool,
) -> Option<IrTexture>
where
    F: FnMut(&str) -> Result<LoadedPackage>,
{
    let pkg_path = pkg_path?;
    if pkg_path.is_empty() {
        return None;
    }
    let key = (
        pkg_path.to_ascii_lowercase(),
        obj_name.unwrap_or("").to_ascii_lowercase(),
    );
    if let Some(t) = cache.get(&key) {
        return t.clone();
    }
    let loaded = match load_pkg(pkg_path) {
        Ok(p) => p,
        Err(e) => {
            warnings.push(format!("texture {pkg_path}: {e}"));
            cache.insert(key, None);
            return None;
        }
    };
    let export = find_texture_export(&loaded.package, obj_name);
    let Some(export) = export else {
        warnings.push(format!("texture {pkg_path}: no Texture2D export"));
        cache.insert(key, None);
        return None;
    };
    match loaded.read_texture(export) {
        Ok(tex) => {
            let final_tex = if as_gltf_normal {
                tex.to_gltf_normal().unwrap_or(tex)
            } else {
                tex
            };
            cache.insert(key, Some(final_tex.clone()));
            Some(final_tex)
        }
        Err(e) => {
            warnings.push(format!("texture {pkg_path} ({}): {e}", export.object_name));
            cache.insert(key, None);
            None
        }
    }
}

fn is_non_2d_texture_import(pkg: &Package, obj: ObjectRef) -> bool {
    let ObjectRef::Import(i) = obj else {
        return false;
    };
    pkg.imports.get(i as usize).is_some_and(|imp| {
        matches!(
            imp.class_name.as_str(),
            "TextureCube" | "TextureCubeArray" | "Texture2DArray" | "VolumeTexture"
        )
    })
}

fn find_texture_export<'a>(pkg: &'a Package, name: Option<&str>) -> Option<&'a ExportEntry> {
    if let Some(n) = name {
        return pkg.exports.iter().find(|e| {
            e.object_name.eq_ignore_ascii_case(n) && export_class_name(pkg, e) == "Texture2D"
        });
    }
    pkg.exports
        .iter()
        .find(|e| export_class_name(pkg, e) == "Texture2D")
}

fn find_material_export<'a>(pkg: &'a Package, name: Option<&str>) -> Result<&'a ExportEntry> {
    let is_mat = |e: &ExportEntry| {
        let c = export_class_name(pkg, e);
        c == "Material" || c.starts_with("MaterialInstance")
    };
    match name {
        Some(n) => pkg
            .exports
            .iter()
            .filter(|e| e.object_name.eq_ignore_ascii_case(n))
            .min_by_key(|e| !is_mat(e)),
        None => pkg.exports.iter().find(|e| is_mat(e)),
    }
    .ok_or_else(|| ParseError::MissingExport {
        name: name.unwrap_or("Material").to_string(),
    })
}

fn read_export_props(loaded: &LoadedPackage, export: &ExportEntry, class: &str) -> Result<Props> {
    let ctx = Ctx::new(&loaded.package)?;
    let off = u64::try_from(export.serial_offset).map_err(|_| ParseError::InvalidData {
        offset: 0,
        message: format!("negative serial offset on {}", export.object_name),
    })?;
    let end = if export.serial_size > 0 {
        off.saturating_add(export.serial_size as u64)
            .min(loaded.data.len() as u64) as usize
    } else {
        loaded.data.len()
    };
    let mut r = BinaryReader::new(&loaded.data[..end]);
    r.seek(off);
    skip_class_serialization_control(&mut r, &ctx)?;
    ctx.read_object_props(&mut r, class)
}

fn default_slot_material(slot_idx: usize) -> IrMaterial {
    let mut m = IrMaterial::new(format!("Slot{slot_idx}"));
    m.note("unlinked material slot");
    m
}

fn package_stem(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .split('.')
        .next()
        .unwrap_or(path)
        .to_string()
}

fn extract_param_name(s: &Props) -> Option<&str> {
    s.get("ParameterInfo")
        .and_then(Prop::as_struct)
        .and_then(|pi| pi.get("Name"))
        .and_then(Prop::as_str)
        .or_else(|| s.get("ParameterName").and_then(Prop::as_str))
}

fn collect_instance_textures(pkg: &Package, props: &Props) -> Vec<TexCandidate> {
    let mut out = Vec::new();
    let Some(arr) = props.get("TextureParameterValues").map(Prop::as_array) else {
        return out;
    };
    for item in arr {
        let Some(s) = item.as_struct() else {
            continue;
        };
        let param_name = extract_param_name(s).map(str::to_string);
        let Some(obj) = s.get("ParameterValue").and_then(Prop::as_object) else {
            continue;
        };
        let obj_ref = ObjectRef::from_raw(obj);
        if is_non_2d_texture_import(pkg, obj_ref) {
            continue;
        }
        if let Some((package, object)) = resolve_object_package_path(pkg, obj_ref) {
            if !package.is_empty() {
                out.push(TexCandidate {
                    package,
                    object,
                    param_name,
                    role_hint: None,
                });
            }
        }
    }
    out
}

fn collect_base_material_textures(
    loaded: &LoadedPackage,
    mat_export: &ExportEntry,
    mat_props: &Props,
) -> Vec<TexCandidate> {
    let pkg = &loaded.package;
    let mut out = Vec::new();

    // 1. Direct Material input connections (`BaseColor.Expression`, `Normal.Expression`, ...)
    let input_roles = [
        ("BaseColor", TexRole::Diffuse),
        ("DiffuseColor", TexRole::Diffuse),
        ("Normal", TexRole::Normal),
        ("Roughness", TexRole::Roughness),
        ("Metallic", TexRole::Metallic),
        ("AmbientOcclusion", TexRole::Ao),
        ("EmissiveColor", TexRole::Emissive),
        ("OpacityMask", TexRole::Mask),
        ("Opacity", TexRole::Mask),
    ];
    for (input_name, role) in input_roles {
        if let Some(expr_idx) = mat_props
            .get(input_name)
            .and_then(Prop::as_struct)
            .and_then(|s| s.get("Expression"))
            .and_then(Prop::as_object)
        {
            if let ObjectRef::Export(i) = ObjectRef::from_raw(expr_idx) {
                if let Some(e) = pkg.exports.get(i as usize) {
                    let c = export_class_name(pkg, e);
                    if let Ok(ep) = read_export_props(loaded, e, &c) {
                        if let Some(cand) = texture_from_expression(pkg, &ep, Some(role)) {
                            out.push(cand);
                        }
                    }
                }
            }
        }
    }

    // 2. CachedExpressionData (`Parameters.TextureValues`, `ReferencedTextures`)
    if let Some(cached) = mat_props
        .get("CachedExpressionData")
        .and_then(Prop::as_struct)
    {
        if let Some(params) = cached.get("Parameters").and_then(Prop::as_struct) {
            for item in params
                .get("TextureValues")
                .map(Prop::as_array)
                .unwrap_or(&[])
            {
                if let Some(obj) = item.as_object() {
                    let obj_ref = ObjectRef::from_raw(obj);
                    if !is_non_2d_texture_import(pkg, obj_ref) {
                        if let Some((package, object)) = resolve_object_package_path(pkg, obj_ref) {
                            if !package.is_empty() {
                                out.push(TexCandidate {
                                    package,
                                    object,
                                    param_name: None,
                                    role_hint: None,
                                });
                            }
                        }
                    }
                }
            }
        }
        for item in cached
            .get("ReferencedTextures")
            .map(Prop::as_array)
            .unwrap_or(&[])
        {
            if let Some(obj) = item.as_object() {
                let obj_ref = ObjectRef::from_raw(obj);
                if !is_non_2d_texture_import(pkg, obj_ref) {
                    if let Some((package, object)) = resolve_object_package_path(pkg, obj_ref) {
                        if !package.is_empty() {
                            out.push(TexCandidate {
                                package,
                                object,
                                param_name: None,
                                role_hint: None,
                            });
                        }
                    }
                }
            }
        }
    }

    // 3. Sibling expression exports (`MaterialExpressionTextureSample*`).
    let mat_idx = pkg
        .exports
        .iter()
        .position(|e| std::ptr::eq(e, mat_export))
        .map(|i| ObjectRef::Export(i as u32));
    for e in &pkg.exports {
        let c = export_class_name(pkg, e);
        if !c.starts_with("MaterialExpressionTextureSample")
            && !c.starts_with("MaterialExpressionTextureObject")
        {
            continue;
        }
        // If another material sits in the same package, only look at children of this material.
        if let Some(m_ref) = mat_idx {
            if !matches!(e.outer, ObjectRef::Null) && e.outer != m_ref {
                continue;
            }
        }
        if let Ok(ep) = read_export_props(loaded, e, &c) {
            if let Some(cand) = texture_from_expression(pkg, &ep, None) {
                out.push(cand);
            }
        }
    }

    // 4. Fallback: Texture2D imports listed directly in the material package.
    if out.is_empty() {
        for (idx, imp) in pkg.imports.iter().enumerate() {
            if imp.class_name == "Texture2D" {
                if let Some((package, object)) =
                    resolve_object_package_path(pkg, ObjectRef::Import(idx as u32))
                {
                    if !package.is_empty() {
                        out.push(TexCandidate {
                            package,
                            object,
                            param_name: None,
                            role_hint: None,
                        });
                    }
                }
            }
        }
    }

    out
}

fn collect_base_material_vector_params(
    loaded: &LoadedPackage,
    mat_export: &ExportEntry,
    mat_props: &Props,
) -> Vec<(String, [f32; 4])> {
    let pkg = &loaded.package;
    let mut out = Vec::new();

    let extract_expr_color = |ep: &Props| -> Option<[f32; 4]> {
        ep.get("DefaultValue")
            .or_else(|| ep.get("Constant"))
            .and_then(extract_rgba)
    };

    for (input_name, param_alias) in [
        ("BaseColor", "BaseColor"),
        ("DiffuseColor", "Diffuse"),
        ("EmissiveColor", "EmissiveColor"),
    ] {
        if let Some(ObjectRef::Export(i)) = mat_props
            .get(input_name)
            .and_then(Prop::as_struct)
            .and_then(|s| s.get("Expression"))
            .and_then(Prop::as_object)
            .map(ObjectRef::from_raw)
        {
            if let Some(e) = pkg.exports.get(i as usize) {
                let c = export_class_name(pkg, e);
                if let Ok(ep) = read_export_props(loaded, e, &c) {
                    if let Some(color) = extract_expr_color(&ep) {
                        let name = ep
                            .get("ParameterName")
                            .and_then(Prop::as_str)
                            .unwrap_or(param_alias)
                            .to_string();
                        out.push((name, color));
                    }
                }
            }
        }
    }

    let Some(m_ref) = pkg
        .exports
        .iter()
        .position(|e| std::ptr::eq(e, mat_export))
        .map(|i| ObjectRef::Export(i as u32))
    else {
        return out;
    };
    for e in &pkg.exports {
        let c = export_class_name(pkg, e);
        if c != "MaterialExpressionVectorParameter" {
            continue;
        }
        if e.outer != m_ref {
            continue;
        }
        if let Ok(ep) = read_export_props(loaded, e, &c) {
            if let (Some(name), Some(color)) = (
                ep.get("ParameterName").and_then(Prop::as_str),
                extract_expr_color(&ep),
            ) {
                out.push((name.to_string(), color));
            }
        }
    }
    drop_alternate_emissive_colors(&mut out);
    out
}

/// A material with several emissive colour parameters ("Red Emissive Color",
/// "Blue Emissive Color") switches between them at run time, masked by a
/// texture; none of them is the material's glow, so none is kept.
fn drop_alternate_emissive_colors(params: &mut Vec<(String, [f32; 4])>) {
    let is_emissive = |name: &str| name.to_ascii_lowercase().contains("emissive");
    let mut names: Vec<String> = params
        .iter()
        .filter(|(n, _)| is_emissive(n))
        .map(|(n, _)| n.to_ascii_lowercase())
        .collect();
    names.sort();
    names.dedup();
    if names.len() > 1 {
        params.retain(|(n, _)| !is_emissive(n));
    }
}

fn texture_from_expression(
    pkg: &Package,
    props: &Props,
    role_hint: Option<TexRole>,
) -> Option<TexCandidate> {
    let obj = props.get("Texture").and_then(Prop::as_object)?;
    let obj_ref = ObjectRef::from_raw(obj);
    if is_non_2d_texture_import(pkg, obj_ref) {
        return None;
    }
    let (package, object) = resolve_object_package_path(pkg, obj_ref)?;
    if package.is_empty() {
        return None;
    }
    let param_name = props
        .get("ParameterName")
        .and_then(Prop::as_str)
        .map(str::to_string);
    let hint = role_hint.or_else(|| {
        props
            .get("SamplerType")
            .and_then(Prop::as_str)
            .and_then(|st| {
                let su = st.to_ascii_uppercase();
                if su.contains("NORMAL") {
                    Some(TexRole::Normal)
                } else if su.contains("ALPHA") {
                    Some(TexRole::Mask)
                } else {
                    None
                }
            })
    });
    Some(TexCandidate {
        package,
        object,
        param_name,
        role_hint: hint,
    })
}

fn apply_blend_and_two_sided(mat: &mut IrMaterial, props: &Props, is_base: bool) {
    if is_base {
        if let Some(bm) = props.get("BlendMode").and_then(parse_blend_mode) {
            mat.blend_mode = bm;
            mat.opacity_mask = bm == BlendMode::Masked;
        }
        if let Some(ts) = props.get("TwoSided").and_then(Prop::as_i64) {
            mat.two_sided = ts != 0;
        }
        if let Some(clip) = props.get("OpacityMaskClipValue").and_then(Prop::as_f64) {
            mat.alpha_cutoff = (clip as f32).clamp(0.0, 1.0);
        }
        if let Some(sm) = props.get("ShadingModel").and_then(parse_is_unlit) {
            mat.unlit = sm;
        }
    } else if let Some(bpo) = props.get("BasePropertyOverrides").and_then(Prop::as_struct) {
        let bpo_flag = |k: &str| bpo.get(k).and_then(Prop::as_i64).unwrap_or(0) != 0;
        if bpo_flag("bOverride_BlendMode") {
            if let Some(bm) = bpo.get("BlendMode").and_then(parse_blend_mode) {
                mat.blend_mode = bm;
                mat.opacity_mask = bm == BlendMode::Masked;
            }
        }
        if bpo_flag("bOverride_TwoSided") {
            if let Some(ts) = bpo.get("TwoSided").and_then(Prop::as_i64) {
                mat.two_sided = ts != 0;
            }
        }
        if bpo_flag("bOverride_OpacityMaskClipValue") {
            if let Some(clip) = bpo.get("OpacityMaskClipValue").and_then(Prop::as_f64) {
                mat.alpha_cutoff = (clip as f32).clamp(0.0, 1.0);
            }
        }
        if bpo_flag("bOverride_ShadingModel") {
            if let Some(sm) = bpo.get("ShadingModel").and_then(parse_is_unlit) {
                mat.unlit = sm;
            }
        }
    }
}

fn parse_is_unlit(prop: &Prop) -> Option<bool> {
    if let Some(s) = prop.as_str() {
        let u = s.to_ascii_uppercase();
        if u.contains("UNLIT") {
            return Some(true);
        }
        if u.contains("MSM_") {
            return Some(false);
        }
    }
    match prop.as_i64()? {
        // EMaterialShadingModel::MSM_Unlit = 0, MSM_DefaultLit = 1, ...
        0 => Some(true),
        _ => Some(false),
    }
}

fn parse_blend_mode(prop: &Prop) -> Option<BlendMode> {
    if let Some(s) = prop.as_str() {
        let u = s.to_ascii_uppercase();
        if u.contains("MASKED") || u.contains("ALPHAHOLDOUT") {
            return Some(BlendMode::Masked);
        }
        if u.contains("TRANSLUCENT") || u.contains("ALPHACOMPOSITE") {
            return Some(BlendMode::Translucent);
        }
        if u.contains("ADDITIVE") {
            return Some(BlendMode::Additive);
        }
        if u.contains("MODULATE") {
            return Some(BlendMode::Modulate);
        }
        if u.contains("OPAQUE") {
            return Some(BlendMode::Opaque);
        }
    }
    match prop.as_i64()? {
        0 => Some(BlendMode::Opaque),
        1 | 6 => Some(BlendMode::Masked),
        2 | 5 => Some(BlendMode::Translucent),
        3 => Some(BlendMode::Additive),
        4 => Some(BlendMode::Modulate),
        _ => None,
    }
}

fn apply_scalar_and_vector_params(mat: &mut IrMaterial, props: &Props) {
    for item in props
        .get("ScalarParameterValues")
        .map(Prop::as_array)
        .unwrap_or(&[])
    {
        let Some(s) = item.as_struct() else {
            continue;
        };
        let Some(name) = extract_param_name(s) else {
            continue;
        };
        let Some(val) = s.get("ParameterValue").and_then(Prop::as_f64) else {
            continue;
        };
        let key = name.to_ascii_lowercase();
        if key == "roughness" || key.contains("roughness") {
            mat.roughness = (val as f32).clamp(0.0, 1.0);
        } else if key == "metallic" || key == "metalness" {
            mat.metallic = (val as f32).clamp(0.0, 1.0);
        }
    }
    for item in props
        .get("VectorParameterValues")
        .map(Prop::as_array)
        .unwrap_or(&[])
    {
        let Some(s) = item.as_struct() else {
            continue;
        };
        let Some(name) = extract_param_name(s) else {
            continue;
        };
        let Some(color) = s.get("ParameterValue").and_then(extract_rgba) else {
            continue;
        };
        apply_named_vector_param(mat, name, color);
    }
}

fn apply_named_vector_param(mat: &mut IrMaterial, name: &str, color: [f32; 4]) {
    let key = name.to_ascii_lowercase();
    if matches!(
        key.as_str(),
        "basecolor"
            | "base_color"
            | "base color"
            | "diffuse"
            | "albedo"
            | "tint"
            | "color"
            | "primarycolor"
            | "primary color"
            | "diffusetint"
            | "basetint"
            | "paintcolor"
            | "bodycolor"
    ) {
        mat.base_color_tint = [color[0], color[1], color[2], 1.0];
    } else if key.contains("emissive") {
        mat.emissive_color = color;
    }
}

fn extract_rgba(prop: &Prop) -> Option<[f32; 4]> {
    match prop {
        Prop::Native(_, v) if v.len() >= 4 => {
            Some([v[0] as f32, v[1] as f32, v[2] as f32, v[3] as f32])
        }
        Prop::Struct(_, s) => {
            let f = |k: &str, d: f32| s.get(k).and_then(Prop::as_f64).map_or(d, |v| v as f32);
            Some([f("R", 1.0), f("G", 1.0), f("B", 1.0), f("A", 1.0)])
        }
        _ => None,
    }
}

fn assign_role(out: &mut ResolvedMaterial, cand: &TexCandidate, role: TexRole) {
    match role {
        TexRole::Diffuse => {
            if out.diffuse_package.is_none() {
                out.diffuse_package = Some(cand.package.clone());
                out.diffuse_object = Some(cand.object.clone());
            }
        }
        TexRole::Normal => {
            if out.normal_package.is_none() {
                out.normal_package = Some(cand.package.clone());
                out.normal_object = Some(cand.object.clone());
            }
        }
        TexRole::Roughness | TexRole::Metallic | TexRole::PackedOrm => {
            if out.roughness_package.is_none() {
                out.roughness_package = Some(cand.package.clone());
            }
        }
        TexRole::Emissive => {
            if out.emissive_package.is_none() {
                out.emissive_package = Some(cand.package.clone());
                out.emissive_object = Some(cand.object.clone());
            }
        }
        TexRole::Mask => {
            if out.mask_package.is_none() {
                out.mask_package = Some(cand.package.clone());
            }
        }
        TexRole::Ao | TexRole::Unknown => {}
    }
}

fn is_utility_texture(package: &str, object: &str) -> bool {
    let p = package.to_ascii_lowercase();
    let o = object.to_ascii_lowercase();
    p.starts_with("/engine/")
        || o.contains("noise")
        || o.contains("pattern")
        || o.contains("gradient")
        || o.contains("lut")
}

fn classify_texture_role(param_name: Option<&str>, tex_name: &str) -> TexRole {
    let tl = tex_name.to_ascii_lowercase();
    if tl.contains("materialmask") {
        return TexRole::Mask;
    }
    if let Some(p) = param_name {
        let pl = p.to_ascii_lowercase();
        let has_token = |tok: &str| pl.split(['_', ' ', '-']).any(|w| w == tok);
        if pl.contains("normal") || pl.contains("bump") || pl.contains("nrm") {
            return TexRole::Normal;
        }
        if pl.contains("diffuse")
            || pl.contains("basecolor")
            || pl.contains("base color")
            || pl.contains("base_color")
            || pl.contains("albedo")
            || pl == "color"
            || pl == "maintex"
        {
            return TexRole::Diffuse;
        }
        if has_token("orm") || has_token("mrao") || has_token("arm") {
            return TexRole::PackedOrm;
        }
        if pl.contains("rough") || pl.contains("spec") {
            return TexRole::Roughness;
        }
        if pl.contains("metal") {
            return TexRole::Metallic;
        }
        if pl.contains("emissive") || pl.contains("glow") {
            return TexRole::Emissive;
        }
        if pl.contains("opacity") || pl == "mask" {
            return TexRole::Mask;
        }
        if has_token("ao") || pl.contains("ambientocclusion") || pl.contains("occlusion") {
            return TexRole::Ao;
        }
    }

    let trimmed = tl.trim_end_matches(|c: char| c.is_ascii_digit());
    let has_suffix = |suffixes: &[&str]| {
        suffixes
            .iter()
            .any(|s| tl.ends_with(s) || trimmed.ends_with(s) || tl.contains(&format!("{s}_")))
    };

    if has_suffix(&[
        "_n",
        "_nrm",
        "_normal",
        "_normals",
        "_norm",
        "_normalmap",
        "_ddn",
    ]) {
        return TexRole::Normal;
    }
    if has_suffix(&[
        "_d",
        "_bc",
        "_diff",
        "_diffuse",
        "_albedo",
        "_basecolor",
        "_c",
        "_col",
        "_color_map",
        "_colormap",
    ]) {
        return TexRole::Diffuse;
    }
    if has_suffix(&["_orm", "_mrao", "_arm", "_mrs", "_comp"]) {
        return TexRole::PackedOrm;
    }
    if has_suffix(&["_ao", "_occ", "_occlusion", "_ambientocclusion", "_cavity"])
        || tex_name
            .trim_end_matches(|c: char| c.is_ascii_digit())
            .ends_with("AO")
    {
        return TexRole::Ao;
    }
    if has_suffix(&["_r", "_rough", "_roughness", "_s", "_spec", "_specular"]) {
        return TexRole::Roughness;
    }
    if has_suffix(&["_m", "_met", "_metal", "_metallic"]) {
        return TexRole::Metallic;
    }
    if has_suffix(&["_e", "_emissive", "_glow"]) {
        return TexRole::Emissive;
    }
    if has_suffix(&["_a", "_alpha", "_opacity", "_mask"]) {
        return TexRole::Mask;
    }
    // Layered-material channel masks and bakes, never a base colour
    // (Infiltrator `*_MaterialMask01`, `*_BootMask`, `*_MatBlend`, `*_Var`,
    // `*_Detail` / `*_Decal` channel packs, `*_Shade` = packed cavity/AO).
    let last = trimmed.rsplit('_').next().unwrap_or(trimmed);
    if last.contains("mask") || ["matblend", "var", "detail", "decal"].contains(&last) {
        return TexRole::Mask;
    }
    if last == "shade" {
        return TexRole::Ao;
    }
    TexRole::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::{EngineGeneration, ImportEntry, PackageHeader, PACKAGE_FILE_TAG};

    #[test]
    fn classifies_parameter_and_suffix_texture_roles() {
        assert_eq!(
            classify_texture_role(None, "Kid_cloth_color_map_001"),
            TexRole::Diffuse
        );
        assert_eq!(classify_texture_role(None, "Kid_shoes_Cavity"), TexRole::Ao);
        assert_eq!(classify_texture_role(None, "Kid_MouthAO"), TexRole::Ao);
        assert_eq!(
            classify_texture_role(Some("BaseColor"), "AnyTex"),
            TexRole::Diffuse
        );
        assert_eq!(
            classify_texture_role(Some("NormalMap"), "AnyTex"),
            TexRole::Normal
        );
        assert_eq!(
            classify_texture_role(None, "T_BioRifle_D"),
            TexRole::Diffuse
        );
        assert_eq!(classify_texture_role(None, "T_BioRifle_N"), TexRole::Normal);
        assert_eq!(
            classify_texture_role(None, "T_BioRifle_S"),
            TexRole::Roughness
        );
        assert_eq!(
            classify_texture_role(None, "T_WP_BioRifle_E"),
            TexRole::Emissive
        );
        assert_eq!(
            classify_texture_role(None, "T_WP_BioRifle_M2"),
            TexRole::Metallic
        );
        assert_eq!(
            classify_texture_role(None, "T_Wall_ORM"),
            TexRole::PackedOrm
        );
        assert_eq!(
            classify_texture_role(None, "86D_Robot_Legs_AO"),
            TexRole::Ao
        );
        assert_eq!(
            classify_texture_role(Some("AmbientOcclusion"), "AnyTex"),
            TexRole::Ao
        );
    }

    #[test]
    fn archive_path_maps_to_game_object_path() {
        assert_eq!(
            game_object_path("Demo/Content/Chars/Knight/Knight.uasset").as_deref(),
            Some("/Game/Chars/Knight/Knight")
        );
        assert_eq!(game_object_path("Engine/Content/Maps/Entry.umap"), None);
        assert_eq!(game_object_path("loose.uasset"), None);
        assert!(contains_ignore_case(
            b"..\0/Game/Chars/KNIGHT\0..",
            b"/game/chars/knight"
        ));
        assert!(!contains_ignore_case(
            b"/Game/Chars/Knigh",
            b"/game/chars/knight"
        ));
    }

    #[test]
    fn alternate_emissive_colors_are_not_a_glow() {
        let color = [0.0, 0.5, 1.0, 0.0];
        let mut one = vec![
            ("EmissiveColor".to_string(), color),
            ("Tint".to_string(), color),
        ];
        drop_alternate_emissive_colors(&mut one);
        assert_eq!(one.len(), 2);
        let mut teams = vec![
            ("Red Emissive Color".to_string(), color),
            ("Tint".to_string(), color),
            ("Blue Emissive Color".to_string(), color),
        ];
        drop_alternate_emissive_colors(&mut teams);
        assert_eq!(teams, vec![("Tint".to_string(), color)]);
    }

    #[test]
    fn named_vector_param_applies_diffuse_and_emissive_colors() {
        let mut mat = IrMaterial::new("Test");
        apply_named_vector_param(&mut mat, "Color", [0.545, 0.545, 0.545, 1.0]);
        assert!((mat.base_color_tint[0] - 0.545).abs() < 1e-6);
        apply_named_vector_param(&mut mat, "EmissiveColor", [0.2, 0.8, 1.0, 1.0]);
        assert!((mat.emissive_color[1] - 0.8).abs() < 1e-6);
    }

    #[test]
    fn unlit_glow_avoids_double_counting_only_the_same_source_or_default_white() {
        let mut image = IrTexture::new("Panel");
        image
            .push_mip(crate::ir::IrTextureMip::new(1, 1, vec![64, 32, 16, 100]).unwrap())
            .unwrap();
        let mut cache = MaterialCache::default();
        cache
            .emissive_textures
            .insert(("/game/sign".into(), "panel".into()), Some(image.clone()));
        use BlendMode::{Masked, Modulate};
        for (pkg, obj, unlit, blend, single_image) in [
            (Some("/Game/SIGN"), "PANEL", true, Masked, true),
            (None, "Panel", true, Masked, true),
            (Some("/Game/Other"), "Panel", true, Masked, false),
            (Some("/Game/Missing"), "Panel", true, Masked, false),
            (Some("/Game/Sign"), "Other", true, Masked, false),
            (Some("/Game/Sign"), "Panel", false, Masked, false),
            (Some("/Game/Sign"), "Panel", true, Modulate, false),
        ] {
            let mut material = IrMaterial::new("Sign");
            material.unlit = unlit;
            material.blend_mode = blend;
            material.base_color_tint[3] = 0.75;
            material.emissive_color = [0.5, 2.0, 0.25, 1.0];
            if let Some(p) = pkg.filter(|&p| p != "/Game/Missing") {
                let mut diffuse = image.clone();
                diffuse.name = obj.into();
                cache.diffuse_textures.insert(
                    (p.to_ascii_lowercase(), obj.to_ascii_lowercase()),
                    Some(diffuse),
                );
            }
            let resolved = ResolvedMaterial {
                material,
                diffuse_package: pkg.map(String::from),
                diffuse_object: pkg.map(|_| obj.into()),
                normal_package: None,
                normal_object: None,
                roughness_package: None,
                mask_package: None,
                emissive_package: Some("/Game/Sign".into()),
                emissive_object: Some("Panel".into()),
                props_warning: None,
            };
            let mut out = ResolvedMeshMaterials::default();
            append_resolved_slot(
                &resolved,
                &mut cache,
                &mut |path| {
                    assert!(path.eq_ignore_ascii_case("/Game/Missing"));
                    Err(ParseError::MissingExport { name: path.into() })
                },
                &mut out,
            );
            let mat = &out.materials[0];
            if pkg == Some("/Game/Missing") {
                assert!(out.diffuse_textures[0].is_none());
                assert!(mat.base_color_map.is_none());
            } else {
                let base = out.diffuse_textures[0].as_ref().unwrap();
                assert_eq!(mat.base_color_map.as_deref(), Some(base.name.as_str()));
                assert_eq!(base.base().unwrap().pixels, [64, 32, 16, 100]);
            }
            if single_image {
                // Both inspection mode and an export with just the base image
                // must still show the sign. The alpha cutoff uses the same texel.
                assert_eq!(mat.base_color_tint, [0.5, 2.0, 0.25, 0.75]);
                assert_eq!(mat.emissive_color, [0.0, 0.0, 0.0, 1.0]);
                assert_eq!(mat.emissive_map, None);
                assert_eq!(out.emissive_textures[0], None);
            } else {
                assert_eq!(mat.emissive_color, resolved.material.emissive_color);
                assert_eq!(mat.base_color_tint, [1.0, 1.0, 1.0, 0.75]);
                assert_eq!(mat.emissive_map.as_deref(), Some("Panel"));
                assert_eq!(out.emissive_textures[0].as_ref(), Some(&image));
            }
        }
    }

    #[test]
    fn missing_emissive_mask_disables_only_the_masked_glow() {
        let mut pkg = material_fixture();
        let mut mesh = IrSkeletalMesh::new("Sign");
        mesh.materials = vec![crate::ir::IrMeshMaterial::default(); 2];
        pkg.slot_materials = vec![
            Some((String::new(), "MaskedGlow".into())),
            Some((String::new(), "ConstantGlow".into())),
        ];
        let mut cache = MaterialCache::default();
        let color = [0.25, 0.5, 1.0, 0.5];
        for name in ["MaskedGlow", "ConstantGlow"] {
            let mut material = IrMaterial::new(name);
            material.emissive_color = color;
            let masked = name == "MaskedGlow";
            cache.materials.insert(
                (pkg.path.to_ascii_lowercase(), name.to_ascii_lowercase()),
                ResolvedMaterial {
                    material,
                    diffuse_package: None,
                    normal_package: None,
                    roughness_package: None,
                    emissive_package: masked.then(|| "/Game/MissingGlow".into()),
                    mask_package: None,
                    diffuse_object: None,
                    normal_object: None,
                    emissive_object: masked.then(|| "MissingGlow".into()),
                    props_warning: None,
                },
            );
        }

        let result = resolve_mesh_materials_cached(&pkg, &mesh, &mut cache, &mut |path| {
            assert_eq!(path, "/Game/MissingGlow");
            Err(ParseError::MissingExport { name: path.into() })
        });
        assert_eq!(result.materials[0].emissive_color, [0.0, 0.0, 0.0, 0.5]);
        assert_eq!(result.materials[1].emissive_color, color);
        assert_eq!(result.emissive_textures, [None, None]);
        assert_eq!(result.warnings.len(), 1);
    }

    #[test]
    fn maps_blend_modes_and_overrides() {
        let mut mat = IrMaterial::new("Test");
        let props = Props(vec![
            ("BlendMode".into(), Prop::Name("BLEND_Masked".into())),
            ("TwoSided".into(), Prop::Bool(true)),
            ("OpacityMaskClipValue".into(), Prop::Float(0.25)),
            ("ShadingModel".into(), Prop::Name("MSM_Unlit".into())),
        ]);
        apply_blend_and_two_sided(&mut mat, &props, true);
        assert_eq!(mat.blend_mode, BlendMode::Masked);
        assert!(mat.opacity_mask);
        assert!(mat.two_sided);
        assert!((mat.alpha_cutoff - 0.25).abs() < 1e-6);
        assert!(mat.unlit);

        // Child override beats parent without changing child unless bOverride_* is set.
        let child_props = Props(vec![(
            "BasePropertyOverrides".into(),
            Prop::Struct(
                "MaterialInstanceBasePropertyOverrides".into(),
                Props(vec![
                    ("bOverride_BlendMode".into(), Prop::Bool(true)),
                    ("BlendMode".into(), Prop::Int(2)),
                    ("bOverride_OpacityMaskClipValue".into(), Prop::Bool(true)),
                    ("OpacityMaskClipValue".into(), Prop::Float(0.6)),
                    ("bOverride_ShadingModel".into(), Prop::Bool(true)),
                    ("ShadingModel".into(), Prop::Int(1)), // MSM_DefaultLit
                ]),
            ),
        )]);
        apply_blend_and_two_sided(&mut mat, &child_props, false);
        assert_eq!(mat.blend_mode, BlendMode::Translucent);
        assert!(!mat.opacity_mask);
        assert!((mat.alpha_cutoff - 0.6).abs() < 1e-6);
        assert!(!mat.unlit);
    }

    #[test]
    fn child_overrides_parent_when_applying_chain_and_cycle_terminates() {
        use crate::package::NameTableEntry;

        // Tagged property payload: `Parent = ObjectProperty(-2)` (Import(1)), then `None`.
        let mut prop_bytes = Vec::new();
        let write_fname = |buf: &mut Vec<u8>, idx: i32| {
            buf.extend_from_slice(&idx.to_le_bytes());
            buf.extend_from_slice(&0i32.to_le_bytes());
        };
        write_fname(&mut prop_bytes, 0); // Name: Parent
        write_fname(&mut prop_bytes, 1); // Type: ObjectProperty
        prop_bytes.extend_from_slice(&4i32.to_le_bytes()); // Size: 4
        prop_bytes.extend_from_slice(&0i32.to_le_bytes()); // ArrayIndex: 0
        prop_bytes.push(0u8); // HasPropertyGuid: 0
        prop_bytes.extend_from_slice(&(-2i32).to_le_bytes()); // Import(1)
        write_fname(&mut prop_bytes, 2); // None

        let names = vec![
            NameTableEntry {
                name: "Parent".into(),
                ..Default::default()
            },
            NameTableEntry {
                name: "ObjectProperty".into(),
                ..Default::default()
            },
            NameTableEntry {
                name: "None".into(),
                ..Default::default()
            },
        ];

        let header = PackageHeader {
            tag: PACKAGE_FILE_TAG,
            generation: EngineGeneration::Ue4,
            version: 513,
            licensee_version: 0,
            legacy_file_version: -7,
            file_version_ue4: 513,
            file_version_ue5: 0,
            total_header_size: 0,
            custom_versions: Vec::new(),
            folder_name: String::new(),
            package_flags: 0,
            name_count: names.len() as i32,
            name_offset: 0,
            export_count: 1,
            export_offset: 0,
            import_count: 2,
            import_offset: 0,
            depends_offset: None,
            guid: None,
            generations: Vec::new(),
            engine_version: None,
            cooker_version: None,
            compression_flags: None,
            compressed_chunks: Vec::new(),
            bulk_data_start_offset: 0,
            unversioned: false,
            soft_object_path_count: 0,
        };
        let child_pkg = Package {
            header,
            names,
            imports: vec![
                ImportEntry {
                    class_package: "CoreUObject".into(),
                    class_name: "Package".into(),
                    outer: ObjectRef::Null,
                    object_name: "/Game/Mat/MI_Parent".into(),
                },
                ImportEntry {
                    class_package: "Engine".into(),
                    class_name: "MaterialInstanceConstant".into(),
                    outer: ObjectRef::Import(0),
                    object_name: "MI_Parent".into(),
                },
            ],
            exports: vec![ExportEntry {
                class: ObjectRef::Import(1),
                super_field: ObjectRef::Null,
                archetype: ObjectRef::Null,
                outer: ObjectRef::Null,
                object_name: "MI_Child".into(),
                flags: 0,
                serial_size: prop_bytes.len() as i64,
                serial_offset: 0,
            }],
            reverse_bytes: false,
            source_dir: None,
        };
        let mut parent_pkg = child_pkg.clone();
        parent_pkg.imports[0].object_name = "/Game/Mat/MI_Child".into();
        parent_pkg.imports[1].object_name = "MI_Child".into();
        parent_pkg.exports[0].object_name = "MI_Parent".into();

        assert_eq!(
            resolve_object_package_path(&child_pkg, ObjectRef::Import(1)),
            Some(("/Game/Mat/MI_Parent".into(), "MI_Parent".into()))
        );
        // Should follow Parent -> MI_Parent -> MI_Child once, hit cycle guard, and return cleanly.
        let loaded_child = LoadedPackage {
            path: "/Game/Mat/MI_Child".into(),
            package: child_pkg.clone(),
            data: prop_bytes.clone(),
            bulk: None,
            optional: None,
            legacy_offset_delta: 0,
            zen: false,
            slot_materials: Vec::new(),
        };
        let mut loads = 0usize;
        let resolved = read_material(&loaded_child, Some("MI_Child"), &mut |path| {
            loads += 1;
            if path == "/Game/Mat/MI_Parent" {
                Ok(LoadedPackage {
                    path: path.into(),
                    package: parent_pkg.clone(),
                    data: prop_bytes.clone(),
                    bulk: None,
                    optional: None,
                    legacy_offset_delta: 0,
                    zen: false,
                    slot_materials: Vec::new(),
                })
            } else {
                panic!("unexpected cycle reload of {path}");
            }
        })
        .unwrap();
        assert_eq!(loads, 1);
        assert_eq!(resolved.material.name, "MI_Child");
    }

    fn test_header() -> PackageHeader {
        PackageHeader {
            tag: PACKAGE_FILE_TAG,
            generation: EngineGeneration::Ue5,
            version: 1010,
            licensee_version: 0,
            legacy_file_version: -8,
            file_version_ue4: 522,
            file_version_ue5: 1010,
            total_header_size: 0,
            custom_versions: Vec::new(),
            folder_name: String::new(),
            package_flags: 0,
            name_count: 0,
            name_offset: 0,
            export_count: 1,
            export_offset: 0,
            import_count: 1,
            import_offset: 0,
            depends_offset: None,
            guid: None,
            generations: Vec::new(),
            engine_version: None,
            cooker_version: None,
            compression_flags: None,
            compressed_chunks: Vec::new(),
            bulk_data_start_offset: 0,
            soft_object_path_count: 0,
            unversioned: false,
        }
    }

    #[test]
    fn find_texture_export_and_fallback_require_texture2d_for_2d_slots() {
        let base_header = test_header();
        for cls in [
            "Texture2D",
            "TextureCube",
            "TextureCubeArray",
            "Texture2DArray",
        ] {
            let pkg = Package {
                header: base_header.clone(),
                names: Vec::new(),
                imports: vec![ImportEntry {
                    class_package: "/Script/CoreUObject".into(),
                    class_name: "Class".into(),
                    outer: ObjectRef::Null,
                    object_name: cls.into(),
                }],
                exports: vec![ExportEntry {
                    class: ObjectRef::Import(0),
                    super_field: ObjectRef::Null,
                    archetype: ObjectRef::Null,
                    outer: ObjectRef::Null,
                    object_name: "T_Obj".into(),
                    flags: 0,
                    serial_size: 0,
                    serial_offset: 0,
                }],
                reverse_bytes: false,
                source_dir: None,
            };
            let expected = (cls == "Texture2D").then_some("T_Obj");
            assert_eq!(
                find_texture_export(&pkg, None).map(|e| e.object_name.as_str()),
                expected,
                "{cls}"
            );
            assert_eq!(
                find_texture_export(&pkg, Some("t_obj")).map(|e| e.object_name.as_str()),
                expected,
                "{cls}"
            );
        }

        let loaded_mat = material_fixture();
        let resolved = read_material(&loaded_mat, Some("M_Body"), &mut |_| {
            Err(ParseError::MissingExport {
                name: "unexpected".into(),
            })
        })
        .unwrap();
        assert_eq!(
            resolved.diffuse_package.as_deref(),
            Some("/Game/Chars/Body")
        );
        assert_eq!(resolved.diffuse_object.as_deref(), Some("T_BodyColor"));
        assert_eq!(
            resolved.material.base_color_map.as_deref(),
            Some("T_BodyColor")
        );
    }

    fn material_fixture() -> LoadedPackage {
        let base_header = test_header();
        // Material with a TextureCube import listed BEFORE a Texture2D import must NOT
        // let the cubemap hijack the unnamed base_color slot.
        let mat_pkg = Package {
            header: PackageHeader {
                export_count: 1,
                import_count: 5,
                ..base_header
            },
            names: Vec::new(),
            imports: vec![
                ImportEntry {
                    class_package: "CoreUObject".into(),
                    class_name: "Package".into(),
                    outer: ObjectRef::Null,
                    object_name: "/Game/Env/EnvCube".into(),
                },
                ImportEntry {
                    class_package: "Engine".into(),
                    class_name: "TextureCube".into(),
                    outer: ObjectRef::Import(0),
                    object_name: "T_EnvCube".into(),
                },
                ImportEntry {
                    class_package: "CoreUObject".into(),
                    class_name: "Package".into(),
                    outer: ObjectRef::Null,
                    object_name: "/Game/Chars/Body".into(),
                },
                ImportEntry {
                    class_package: "Engine".into(),
                    class_name: "Texture2D".into(),
                    outer: ObjectRef::Import(2),
                    object_name: "T_BodyColor".into(),
                },
                ImportEntry {
                    class_package: "Engine".into(),
                    class_name: "Class".into(),
                    outer: ObjectRef::Null,
                    object_name: "Material".into(),
                },
            ],
            exports: vec![ExportEntry {
                class: ObjectRef::Import(4),
                super_field: ObjectRef::Null,
                archetype: ObjectRef::Null,
                outer: ObjectRef::Null,
                object_name: "M_Body".into(),
                flags: 0,
                serial_size: 0,
                serial_offset: 0,
            }],
            reverse_bytes: false,
            source_dir: None,
        };
        LoadedPackage {
            path: "/Game/Chars/M_Body".into(),
            package: mat_pkg,
            data: Vec::new(),
            bulk: None,
            optional: None,
            legacy_offset_delta: 0,
            zen: false,
            slot_materials: Vec::new(),
        }
    }

    #[test]
    fn named_material_prefers_material_class() {
        let mut pkg = material_fixture().package;
        let mut mesh = pkg.exports[0].clone();
        mesh.class = ObjectRef::Import(0);
        pkg.imports[0].object_name = "StaticMesh".into();
        pkg.exports.insert(0, mesh);
        let mat = find_material_export(&pkg, Some("m_body")).unwrap();
        assert_eq!(export_class_name(&pkg, mat), "Material");
    }

    #[test]
    fn named_export_miss_never_returns_unrelated_asset() {
        let mut pkg = material_fixture().package;
        let mut tex = pkg.exports[0].clone();
        tex.class = ObjectRef::Import(0);
        tex.object_name = "T_Body".into();
        pkg.imports[0].object_name = "Texture2D".into();
        pkg.exports.push(tex);
        assert!(find_texture_export(&pkg, Some("T_Missing")).is_none());
        assert!(matches!(
            find_material_export(&pkg, Some("M_Missing")),
            Err(ParseError::MissingExport { .. })
        ));
        assert_eq!(
            find_texture_export(&pkg, None).unwrap().object_name,
            "T_Body"
        );
        assert_eq!(
            find_material_export(&pkg, None).unwrap().object_name,
            "M_Body"
        );
    }

    #[test]
    fn material_masks_never_supply_fallback_color() {
        let mut loaded = material_fixture();
        for name in [
            "T_Body_MaterialMask_Red",
            "T_Body_MaterialMask_01",
            "T_Body_MaterialMask01",
        ] {
            assert_eq!(
                classify_texture_role(Some("BaseColor"), name),
                TexRole::Mask
            );
            loaded.package.imports[3].object_name = name.into();
            let resolved = read_material(&loaded, None, &mut |_| unreachable!()).unwrap();
            assert!(resolved.material.base_color_map.is_none(), "{name}");
        }
    }

    #[test]
    fn local_override_keeps_level_path() {
        let mut level = material_fixture();
        level.path = "Demo/Content/Map.umap".into();
        let props = Props(vec![
            ("SkeletalMesh".into(), Prop::Object(-2)),
            (
                "OverrideMaterials".into(),
                Prop::Array(vec![Prop::Object(1), Prop::Object(0), Prop::Object(-4)]),
            ),
        ]);
        assert_eq!(
            component_materials(&level, &props, "/Game/Env/EnvCube"),
            [
                Some((level.path.clone(), "M_Body".into())),
                None,
                Some(("/Game/Chars/Body".into(), "T_BodyColor".into())),
            ]
        );
    }

    #[test]
    fn level_mesh_falls_back_to_skinned_asset() {
        let mut level = material_fixture();
        level.package.imports[3].class_name = "SkeletalMesh".into();
        for (primary, alternate) in [
            (Some(-4), None),
            (None, Some(-4)),
            (Some(0), Some(-4)),
            (Some(-4), Some(-2)),
        ] {
            let mut props = Props(vec![(
                "OverrideMaterials".into(),
                Prop::Array(vec![Prop::Object(1)]),
            )]);
            for (key, raw) in [("SkeletalMesh", primary), ("SkinnedAsset", alternate)] {
                if let Some(raw) = raw {
                    props.0.push((key.into(), Prop::Object(raw)));
                }
            }
            assert_eq!(super::super::level::skeletal_mesh_ref(&props), Some(-4));
            assert_eq!(
                component_materials(&level, &props, "/Game/Chars/Body"),
                [Some((level.path.clone(), "M_Body".into()))]
            );
            assert!(component_materials(&level, &props, "/Game/Other").is_empty());
        }
    }

    #[test]
    fn level_search_recognizes_utf16_paths() {
        let mut raw = (-9i32).to_le_bytes().to_vec();
        raw.extend("/Game/英雄\0".encode_utf16().flat_map(u16::to_le_bytes));
        assert!(contains_package_path(&raw, "/game/英雄"));
        assert!(!contains_package_path(&raw, "/game/other"));
    }

    #[test]
    fn unreadable_properties_warn_and_keep_texture_fallback() {
        let mut loaded = material_fixture();
        loaded.package.names.push(crate::package::NameTableEntry {
            name: "None".into(),
            ..Default::default()
        });
        loaded.data = vec![0; 8];
        loaded.package.exports[0].serial_size = 4;
        let resolved = read_material(&loaded, None, &mut |_| unreachable!()).unwrap();
        assert!(resolved
            .material
            .fidelity_note
            .as_deref()
            .unwrap()
            .contains("M_Body properties"));
        assert_eq!(resolved.diffuse_object.as_deref(), Some("T_BodyColor"));
        loaded.package.exports[0].serial_size = 8;
        let valid = read_material(&loaded, None, &mut |_| unreachable!()).unwrap();
        assert!(valid.material.fidelity_note.is_none());
    }
}
