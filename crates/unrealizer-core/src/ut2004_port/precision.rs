// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Unified cross-engine mathematical precision porting pipeline (UE1–UE5 -> UT2004 / glTF).
//!
//! Wires [`crate::convert::precision_retarget`] across all 5 Unreal Engine
//! generations (`UE1`, `UE2`, `UE3`, `UE4`, `UE5`) without touching legacy
//! WIP adapters, supporting both Mode B1 (`RebindToTarget`) and Mode B2
//! (`PreserveSourceRig`) plus self-contained `.glb` visual proof export.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::assets::common::export_class_name;
use crate::assets::{ue2, ue3};
use crate::convert::character::{
    load_ue1_skeletal_closure, load_ue1_vertex_closure, load_ue3_closure, load_ue45_closure,
};
use crate::convert::precision_retarget::convention::{
    eval_world_transforms_with_locals, quat_angle_deg, quat_slerp, sample_anim_locals,
    swing_rotation_mat3, vec3_add, vec3_cross, vec3_dist, vec3_dot, vec3_len, vec3_normalize,
    vec3_scale, vec3_sub,
};
use crate::convert::precision_retarget::motion_fit::{
    is_descendant_of, solve_two_bone_limb_ik_with_context, LimbIkContext,
};
use crate::convert::precision_retarget::{
    build_collapse_map, convert_skeleton_to_legacy_unreal, eval_world_bind_transforms,
    eval_world_frame_transforms, evaluate_precision_port, local_to_stored_quat,
    rebind_mesh_with_conventions, retarget_animation_precision, sanitize_mesh_seams_and_lr,
    stored_to_local_quat, weld_mesh_seam_positions, MotionFitOptions, PrecisionPortReport,
    RebindOptions, SkeletonConvention,
};
use crate::convert::vertex_to_skeletal::procrustes::{
    enforce_quat_continuity, eval_lbs_mesh, mat3_det, mat3_mul, mat3_mul_vec, mat3_to_quat,
    mat3_transpose, quat_mul, quat_normalize, quat_to_mat3, Mat3, Transform3, MAT3_IDENTITY,
    QUAT_IDENTITY,
};
use crate::convert::vertex_to_skeletal::{
    bake_character_vertex_to_skeletal, SkeletalBakePreset, VertexToSkeletalOptions,
};
use crate::error::{ParseError, Result};
use crate::games::sanitize_name;
use crate::games::ut2004::{
    character_files_with_team, slot_texture_names, stock_content, SlotTeamSkins,
};
use crate::ir::closure::{CharacterClosure, CharacterSource};
use crate::ir::{IrAnimSequence, IrBone, IrBoneTrack, IrCharacter, IrSkeletalMesh};
use crate::mixer::rig::CanonicalBone;
use crate::package::ue_version::{default_version, set_thread_override, ue, UeVersion};
use crate::package::{EngineGeneration, Package};

use super::adapters::{load_ue2_port_source, load_unreal2_source, merge_head_closure_into_body};
use super::pose::{floor_z as measure_floor_z, rotator_quat, Rig};
use super::team::{resolve_team_skin, TextureSearch};
use super::upl::{audit_upl, parse_upl};
use super::verify::{
    find_joint, guess_female, pick_stock_archetype, verify_character_against_stock,
    PortVerifyReport, VerifyThresholds,
};

/// Source engine generation for unified precision character porting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum PrecisionSourceEngine {
    Ue1,
    Ue2,
    Ue3,
    Ue4,
    Ue5,
}

impl PrecisionSourceEngine {
    /// Parse an engine or game alias (`ue1`/`ut99`, `ue2`/`uc1`/`uc2`/`unreal2`/`u2`/`ut2004`, `ue3`/`ut3`, `ue4`, `ue5`).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ue1" | "ut99" => Some(Self::Ue1),
            "ue2" | "uc1" | "uc2" | "unreal2" | "u2" | "ut2004" => Some(Self::Ue2),
            "ue3" | "ut3" => Some(Self::Ue3),
            "ue4" => Some(Self::Ue4),
            "ue5" => Some(Self::Ue5),
            _ => None,
        }
    }
}

impl std::fmt::Display for PrecisionSourceEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ue1 => f.write_str("UE1"),
            Self::Ue2 => f.write_str("UE2"),
            Self::Ue3 => f.write_str("UE3"),
            Self::Ue4 => f.write_str("UE4"),
            Self::Ue5 => f.write_str("UE5"),
        }
    }
}

/// Rig transfer strategy used by [`port_character_precision`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum PrecisionPortMode {
    /// Automatically choose [`Self::RebindToTarget`] for unrigged UE1 meshes
    /// and UE4/UE5 assets with `< 6` native clips, and [`Self::PreserveSourceRig`]
    /// for UE2/UE3 or richly animated source assets.
    Auto,
    /// Mode B1: Re-skin the source mesh onto the target stock skeleton.
    RebindToTarget,
    /// Mode B2: Keep the source skeleton (aligning scale/facing/floor) and
    /// precision-retarget stock animations onto it.
    PreserveSourceRig,
}

impl PrecisionPortMode {
    /// Parse a rig transfer mode (`auto`, `rebind`/`b1`/`rebind-to-target`, `preserve`/`b2`/`preserve-source-rig`).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "rebind" | "b1" | "rebind-to-target" => Some(Self::RebindToTarget),
            "preserve" | "b2" | "preserve-source-rig" => Some(Self::PreserveSourceRig),
            _ => None,
        }
    }
}

impl std::fmt::Display for PrecisionPortMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auto => f.write_str("auto"),
            Self::RebindToTarget => f.write_str("B1:rebind"),
            Self::PreserveSourceRig => f.write_str("B2:preserve"),
        }
    }
}

/// Configuration for [`port_character_precision`].
#[derive(Debug, Clone)]
pub struct PrecisionPortConfig {
    pub mode: PrecisionPortMode,
    /// Maximum bone influences per vertex (`4` default for UT2004).
    pub max_influences: usize,
    /// Fraction `[0.0, 1.0]` of distal twist routed to `*Roll*`/`*Twist*` bones.
    pub distribute_twist_ratio: f32,
    /// Target stock animation names to transfer/retarget; if empty, uses all stock clips.
    pub retarget_slots: Vec<String>,
    /// Optional `.glb` output path for visual proof renders.
    pub export_glb_path: Option<PathBuf>,
}

impl Default for PrecisionPortConfig {
    fn default() -> Self {
        Self {
            mode: PrecisionPortMode::Auto,
            max_influences: 4,
            distribute_twist_ratio: 0.5,
            retarget_slots: Vec::new(),
            export_glb_path: None,
        }
    }
}

/// Result and quantitative verification report produced by [`port_character_precision`].
#[derive(Debug, Clone)]
pub struct PrecisionPortOutput {
    pub engine: PrecisionSourceEngine,
    pub source_name: String,
    pub mode_used: PrecisionPortMode,
    pub character: IrCharacter,
    pub report: PrecisionPortReport,
    pub scale_applied: f32,
    pub folded_bones: usize,
    pub retargeted_clips: usize,
    pub weapon_grip_solved: bool,
}

/// Summary metadata and verification gates produced by [`stage_precision_port_to_ut2004`].
#[derive(Debug, Clone, Serialize)]
pub struct PrecisionStageSummary {
    pub engine: PrecisionSourceEngine,
    pub source_name: String,
    pub mode_used: PrecisionPortMode,
    pub package_name: String,
    pub display_name: String,
    pub stock_baseline: Option<String>,
    pub scale_applied: f32,
    pub folded_bones: usize,
    pub retargeted_clips: usize,
    pub weapon_grip_solved: bool,
    pub precision_report: PrecisionPortReport,
    pub verification: Option<PortVerifyReport>,
    pub notes: Vec<String>,
}

/// Staged UT2004 package build files, verification summary, and calibrated character.
pub struct PrecisionStageOutput {
    pub summary: PrecisionStageSummary,
    pub files: HashMap<PathBuf, Vec<u8>>,
    pub character: IrCharacter,
}

struct ThreadUeVersionGuard;

impl ThreadUeVersionGuard {
    fn set(ver: UeVersion) -> Self {
        set_thread_override(Some(ver));
        Self
    }
}

impl Drop for ThreadUeVersionGuard {
    fn drop(&mut self) {
        set_thread_override(None);
    }
}

fn is_valid_loaded_character(ch: &IrCharacter) -> bool {
    !ch.mesh.vertices.is_empty()
        && !ch.skeleton.bones.is_empty()
        && ch
            .mesh
            .vertices
            .iter()
            .all(|v| v.position.iter().all(|x| x.is_finite()))
}

/// Load a character from disk for any engine (`UE1`–`UE5`) using existing
/// `convert::character` / `ut2004_port` loaders.
///
/// For `Ue1`, unrigged vertex-animated `LodMesh`/`Mesh` assets (`bones.len() <= 1 &&
/// !morph_targets.is_empty()`) are automatically baked into a clean `GameReady`
/// skeletal rig via [`bake_character_vertex_to_skeletal`].
pub fn load_precision_source(
    engine: PrecisionSourceEngine,
    path: &Path,
    mesh_name: Option<&str>,
) -> Result<IrCharacter> {
    let closure = load_precision_closure(engine, path, None, mesh_name, None, false, &[])?;
    Ok(closure.character)
}

/// Load a character closure (mesh, skeleton, animations, textures, materials)
/// from disk for any engine (`UE1`–`UE5`).
pub fn load_precision_closure(
    engine: PrecisionSourceEngine,
    path: &Path,
    package_in_umod: Option<&str>,
    mesh_name: Option<&str>,
    head_mesh: Option<&str>,
    no_auto_head: bool,
    extra_paths: &[PathBuf],
) -> Result<CharacterClosure> {
    let pkg_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Character")
        .to_string();

    match engine {
        PrecisionSourceEngine::Ue1 => {
            let raw = std::fs::read(path)?;
            let data = Package::decompress_if_compressed(raw)?;
            let pkg = Package::parse(&data)?;
            let source = CharacterSource::Ue1Package {
                path: path.display().to_string(),
                package_name: pkg_stem,
                object_name: mesh_name.map(String::from),
            };
            let search_dirs = collect_search_dirs(path);
            let mut extra_loaded: Vec<(Package, Vec<u8>)> = Vec::new();
            for extra in extra_paths {
                if let Ok(eraw) = std::fs::read(extra) {
                    if let Ok(edata) = Package::decompress_if_compressed(eraw) {
                        if let Ok(epkg) = Package::parse(&edata) {
                            extra_loaded.push((epkg, edata));
                        }
                    }
                }
            }
            let extra_refs: Vec<(&Package, &[u8])> = extra_loaded
                .iter()
                .map(|(p, b)| (p, b.as_slice()))
                .collect();

            let has_skeletal = pkg.exports.iter().any(|e| {
                export_class_name(&pkg, e).eq_ignore_ascii_case("SkeletalMesh")
                    && mesh_name.is_none_or(|n| e.object_name.eq_ignore_ascii_case(n))
            });
            if has_skeletal {
                let mut closure = load_ue1_skeletal_closure(
                    source,
                    &pkg,
                    &data,
                    mesh_name,
                    &extra_refs,
                    &search_dirs,
                )?;
                closure.character.sync_mesh_skeleton();
                return Ok(closure);
            }

            let mut closure =
                load_ue1_vertex_closure(source, &pkg, &data, mesh_name, &extra_refs, &search_dirs)?;
            if closure.character.skeleton.bones.len() <= 1
                && !closure.character.mesh.morph_targets.is_empty()
            {
                let bake_opts = VertexToSkeletalOptions::for_preset(SkeletalBakePreset::GameReady);
                let (baked, _bake_report) =
                    bake_character_vertex_to_skeletal(&closure.character, &bake_opts)?;
                closure.character = baked;
            }
            closure.character.sync_mesh_skeleton();
            Ok(closure)
        }
        PrecisionSourceEngine::Ue2 => {
            let is_gem = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("gem"));
            let mut bundle = if is_gem {
                load_unreal2_source(path, mesh_name, extra_paths)?
            } else {
                load_ue2_port_source(
                    path,
                    package_in_umod,
                    mesh_name,
                    head_mesh,
                    no_auto_head,
                    extra_paths,
                )?
            };
            bundle.closure.character.sync_mesh_skeleton();
            Ok(bundle.closure)
        }
        PrecisionSourceEngine::Ue3 => {
            let raw = std::fs::read(path)?;
            let data = Package::decompress_if_compressed(raw)?;
            let pkg = Package::parse(&data)?;
            let source = CharacterSource::Ue3Package {
                path: path.display().to_string(),
                package_name: pkg_stem.clone(),
                object_name: mesh_name.map(String::from),
            };
            let mut closure = load_ue3_closure(source, &pkg, &data, mesh_name)?;
            if let Some(head) = head_mesh {
                let head_source = CharacterSource::Ue3Package {
                    path: path.display().to_string(),
                    package_name: pkg_stem,
                    object_name: Some(head.to_string()),
                };
                let head_closure = load_ue3_closure(head_source, &pkg, &data, Some(head))?;
                merge_head_closure_into_body(&mut closure, &head_closure);
            }
            augment_ue3_closure_from_extras(&mut closure, &pkg, &data, extra_paths);
            closure.character.sync_mesh_skeleton();
            Ok(closure)
        }
        PrecisionSourceEngine::Ue4 | PrecisionSourceEngine::Ue5 => {
            let source = CharacterSource::Ue45Package {
                path: path.display().to_string(),
                package_name: pkg_stem,
                object_name: mesh_name.map(String::from),
            };
            let initial_err = match load_ue45_closure(source.clone(), path, mesh_name) {
                Ok(mut closure) => {
                    closure.character.sync_mesh_skeleton();
                    if is_valid_loaded_character(&closure.character) {
                        return Ok(closure);
                    }
                    ParseError::InvalidData {
                        offset: 0,
                        message: format!(
                            "{}: loaded character has invalid geometry/skeleton (verts={}, bones={})",
                            path.display(),
                            closure.character.mesh.vertices.len(),
                            closure.character.skeleton.bones.len()
                        ),
                    }
                }
                Err(err) => err,
            };

            if default_version().is_some() {
                return Err(initial_err);
            }

            let fallbacks: &[UeVersion] = match engine {
                PrecisionSourceEngine::Ue4 => {
                    &[ue(4, 18), ue(4, 27), ue(4, 25), ue(4, 22), ue(4, 15)]
                }
                PrecisionSourceEngine::Ue5 => &[ue(5, 1), ue(5, 3), ue(5, 4), ue(5, 7)],
                _ => &[],
            };
            let mut tried = Vec::with_capacity(fallbacks.len());
            for &ver in fallbacks {
                tried.push(ver.to_string());
                let _guard = ThreadUeVersionGuard::set(ver);
                if let Ok(mut closure) = load_ue45_closure(source.clone(), path, mesh_name) {
                    closure.character.sync_mesh_skeleton();
                    if is_valid_loaded_character(&closure.character) {
                        return Ok(closure);
                    }
                }
            }
            Err(ParseError::InvalidData {
                offset: 0,
                message: format!(
                    "{}: failed to load {engine} character (tried fallback versions [{}]): {initial_err}",
                    path.display(),
                    tried.join(", ")
                ),
            })
        }
    }
}

fn augment_ue3_closure_from_extras(
    closure: &mut CharacterClosure,
    pkg: &Package,
    data: &[u8],
    extra_paths: &[PathBuf],
) {
    if extra_paths.is_empty() {
        return;
    }
    let mut existing_anims: HashSet<String> = closure
        .character
        .animations
        .iter()
        .map(|a| a.name.to_ascii_lowercase())
        .collect();
    let read_extra = |path: &Path| {
        let bytes = Package::decompress_if_compressed(std::fs::read(path).ok()?).ok()?;
        let package = Package::parse(&bytes).ok()?;
        (package.header.generation == EngineGeneration::Ue3).then_some((package, bytes))
    };
    let mut pending: Vec<Option<(String, usize)>> = vec![None; closure.textures.len()];
    for (index, extra) in extra_paths.iter().enumerate() {
        let Some((epkg, edata)) = read_extra(extra) else {
            continue;
        };
        // Resolve missing diffuse slot textures from extra UE3 packages.
        for (i, unresolved) in pending.iter_mut().enumerate() {
            if closure.textures[i].is_some() {
                continue;
            }
            if let Some((dn, _)) = unresolved {
                if let Ok(tex) = epkg.texture_by_name(dn, &edata) {
                    closure.textures[i] = Some(tex);
                    *unresolved = None;
                    continue;
                }
            }
            let mat_ref = closure
                .character
                .mesh
                .materials
                .get(i)
                .map_or(0, |m| m.texture_ref);
            let mat_name = crate::assets::common::object_name(
                pkg,
                crate::package::ObjectRef::from_raw(mat_ref),
            );
            let diff_name = ue3::material::read_material_info(pkg, data, mat_ref)
                .and_then(|m| m.diffuse_ref.or(m.emissive_ref))
                .or_else(|| ue3::material::diffuse_texture(pkg, data, mat_ref))
                .map(|r| {
                    crate::assets::common::object_name(pkg, crate::package::ObjectRef::from_raw(r))
                })
                .or_else(|| {
                    epkg.exports.iter().enumerate().find_map(|(idx, e)| {
                        if !e.object_name.eq_ignore_ascii_case(&mat_name) {
                            return None;
                        }
                        let exp_ref = idx as i32 + 1;
                        // The material reader recognizes all instance classes case-insensitively.
                        let m = ue3::material::read_material_info(&epkg, &edata, exp_ref)?;
                        m.diffuse_ref
                            .or(m.emissive_ref)
                            .or_else(|| ue3::material::diffuse_texture(&epkg, &edata, exp_ref))
                            .map(|r| {
                                crate::assets::common::object_name(
                                    &epkg,
                                    crate::package::ObjectRef::from_raw(r),
                                )
                            })
                    })
                });
            if let Some(dn) = diff_name {
                if let Ok(tex) = pkg
                    .texture_by_name(&dn, data)
                    .or_else(|_| epkg.texture_by_name(&dn, &edata))
                {
                    closure.textures[i] = Some(tex);
                    *unresolved = None;
                } else {
                    unresolved.get_or_insert((dn, index));
                }
            }
        }
        // Load matching AnimSet sequences without mutating the skeleton.
        for set in epkg
            .exports
            .iter()
            .filter(|e| export_class_name(&epkg, e).eq_ignore_ascii_case("AnimSet"))
        {
            let skeleton = &closure.character.skeleton;
            let overlap = ue3::anim_set_track_bones(&epkg, set, &edata)
                .map(|bones| {
                    bones
                        .iter()
                        .filter(|b| skeleton.bone_index(b).is_some())
                        .count()
                })
                .unwrap_or(0);
            if overlap < 4 {
                continue;
            }
            if let Ok(seqs) = ue3::read_anim_set(&epkg, set, &edata, skeleton) {
                for s in seqs {
                    if existing_anims.insert(s.name.to_ascii_lowercase()) {
                        closure.character.animations.push(s);
                    }
                }
            }
        }
    }
    // An imported material can name a texture in an earlier package. Keep
    // just the names between passes, not every decompressed package.
    for (index, extra) in extra_paths.iter().enumerate() {
        if !pending.iter().flatten().any(|(_, at)| index < *at) {
            break;
        }
        let Some((epkg, edata)) = read_extra(extra) else {
            continue;
        };
        for (slot, name) in closure.textures.iter_mut().zip(&mut pending) {
            let Some((dn, at)) = name else { continue };
            if index < *at {
                if let Ok(tex) = epkg.texture_by_name(dn, &edata) {
                    *slot = Some(tex);
                    *name = None;
                }
            }
        }
    }
}

/// Load the best matching stock UT2004 baseline character from `ut2004_root`
/// (`HumanFemaleA.ukx` / `HumanMaleA.ukx` via [`guess_female`], with fallback).
pub fn load_precision_stock_baseline(
    ut2004_root: &Path,
    subject: &IrCharacter,
    package_name_hint: Option<&str>,
) -> Result<(String, IrCharacter)> {
    let is_female = guess_female(&subject.name, &subject.skeleton)
        || package_name_hint.is_some_and(|n| guess_female(n, &subject.skeleton));
    let candidates = if is_female {
        [
            ("HumanFemaleA.ukx", "MercFemaleA"),
            ("HumanMaleA.ukx", "MercMaleD"),
        ]
    } else {
        [
            ("HumanMaleA.ukx", "MercMaleD"),
            ("HumanFemaleA.ukx", "MercFemaleA"),
        ]
    };
    let anim_dir = ut2004_root.join("Animations");
    for (file, mesh) in candidates {
        let path = anim_dir.join(file);
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(pkg) = Package::parse(&bytes) else {
            continue;
        };
        if let Ok(ch) = ue2::read_character_named(&pkg, &bytes, Some(mesh)) {
            let stem = file.strip_suffix(".ukx").unwrap_or(file);
            return Ok((format!("{stem}.{mesh}"), ch));
        }
    }
    pick_stock_archetype(ut2004_root, subject)
}

/// Port `source` to match `target_stock` using the unified precision pipeline
/// (Mode B1 [`PrecisionPortMode::RebindToTarget`] or Mode B2
/// [`PrecisionPortMode::PreserveSourceRig`]) and validate all gates.
pub fn port_character_precision(
    source: &IrCharacter,
    engine: PrecisionSourceEngine,
    target_stock: &IrCharacter,
    config: &PrecisionPortConfig,
) -> Result<PrecisionPortOutput> {
    if source.mesh.vertices.is_empty() {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("{}: source mesh has no vertices", source.name),
        });
    }
    if target_stock.skeleton.bones.is_empty() {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("{}: target stock skeleton has no bones", target_stock.name),
        });
    }

    // 1. Normalize target stock into UT2004 pawn space (baking any LegacyMeshPlacement).
    let mut stock_norm = normalize_to_pawn_space(target_stock);
    to_legacy_unreal(&mut stock_norm);

    let base = measure_stock_baseline(&stock_norm)?;

    let selected_stock_anims = select_stock_animations(&stock_norm, &config.retarget_slots)?;
    let mode_used = resolve_port_mode(config.mode, engine, source);

    let (character, scale_applied, folded_bones, retargeted_clips, weapon_grip_solved) =
        match mode_used {
            PrecisionPortMode::RebindToTarget => {
                port_mode_b1(source, &stock_norm, &selected_stock_anims, &base, config)?
            }
            PrecisionPortMode::PreserveSourceRig => {
                port_mode_b2(source, &stock_norm, &selected_stock_anims, &base, config)?
            }
            PrecisionPortMode::Auto => unreachable!("resolve_port_mode returns concrete mode"),
        };

    // The generic precision gate assumes +X. UT2004 uses the socket's -Z.
    let mut report = evaluate_precision_port(
        &character.mesh,
        SkeletonConvention::LegacyUnreal,
        &character.animations,
        None,
    );
    let orientation = find_weapon_bone_idx(&character.mesh)
        .filter(|_| weapon_grip_solved)
        .map(|wb| {
            super::verify::weapon_orientation(
                mat3_to_quat(&idle_pose(&character)[wb].0),
                mat3_to_quat(&base.weapon_rotation),
                VerifyThresholds::default().barrel_axis,
            )
        });
    report.barrel_dot = orientation.map(|(dot, _)| dot);
    let min_dot =
        crate::convert::precision_retarget::PrecisionGateOptions::default().min_barrel_dot;
    if !orientation
        .is_some_and(|(dot, degrees)| dot >= min_dot && degrees.to_radians().cos() >= min_dot)
    {
        report.passed = false;
        report
            .notes
            .retain(|note| note != "all precision gates passed");
        report.notes.push(match orientation {
            Some((dot, degrees)) => {
                format!("weapon barrel dot {dot:.3}, rotation error {degrees:.1} degrees")
            }
            None => "weapon grip could not be solved".into(),
        });
    }

    // Convert ported character back to Standard IR so all downstream consumers
    // (glTF/FBX/PSK/PSA exporters, viewer, and verify::Rig) see Standard IR.
    let mut character = character;
    character.mesh.meters_per_uu = crate::ir::scale::METERS_PER_UU_UE1_UE2;
    crate::convert::precision_retarget::convention::convert_skeleton_to_standard(
        &mut character.skeleton,
        &mut character.animations,
        SkeletonConvention::LegacyUnreal,
    );
    character.sync_mesh_skeleton();

    if let Some(ref glb_path) = config.export_glb_path {
        if let Some(parent) = glb_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        // The loader does not always retain the source path. Only replace a GLB,
        // even if an output alias points back to an input package.
        if glb_path.try_exists()? {
            use std::io::Read;
            let mut magic = [0; 4];
            if !glb_path.is_file()
                || std::fs::File::open(glb_path)?
                    .read_exact(&mut magic)
                    .is_err()
                || &magic != b"glTF"
            {
                return Err(ParseError::InvalidData {
                    offset: 0,
                    message: format!("refusing to overwrite non-GLB file {}", glb_path.display()),
                });
            }
        }
        let glb_bytes = crate::export::gltf::export_character_glb(&character)?;
        crate::files::write_atomic(glb_path, &glb_bytes)?;
    }

    Ok(PrecisionPortOutput {
        engine,
        source_name: source.name.clone(),
        mode_used,
        character,
        report,
        scale_applied,
        folded_bones,
        retargeted_clips,
        weapon_grip_solved,
    })
}

/// Stage a [`PrecisionPortOutput`] into ready-to-compile UT2004 package files
/// (`.psk`, `.psa`, `.tga`, `.uc`, `.upl`, optional `KarmaData/<pkg>.ka`, and
/// `port_report.json`) with calibrated `#exec MESH ATTACHNAME` sockets,
/// `.upl` metadata/ragdoll updates, and optional stock verification.
#[allow(clippy::too_many_arguments)]
pub fn stage_precision_port_to_ut2004(
    output: PrecisionPortOutput,
    source_closure: Option<&CharacterClosure>,
    package_name: &str,
    ut2004_root: Option<&Path>,
    stock_baseline: Option<&str>,
    stock_character: Option<&IrCharacter>,
    team_search_paths: &[PathBuf],
) -> Result<PrecisionStageOutput> {
    let package_name = sanitize_name(package_name);
    super::port::check_port_name(&package_name)?;
    let mut notes: Vec<String> = Vec::new();

    let self_upl = format!("{package_name}.upl");
    let stock_names = ut2004_root
        .map(|r| load_stock_upl_names(r, &self_upl))
        .unwrap_or_default();
    let mut display_name = package_name.clone();
    if stock_names.contains(&display_name.to_ascii_lowercase()) {
        let suffix = match output.engine {
            PrecisionSourceEngine::Ue1 => "_UT99",
            PrecisionSourceEngine::Ue2 => "_UE2",
            PrecisionSourceEngine::Ue3 => "_UT3",
            PrecisionSourceEngine::Ue4 => "_UE4",
            PrecisionSourceEngine::Ue5 => "_UE5",
        };
        let base = format!("{package_name}{suffix}");
        let mut cand = base.clone();
        let mut idx = 2usize;
        while stock_names.contains(&cand.to_ascii_lowercase()) {
            cand = format!("{base}_{idx}");
            idx += 1;
        }
        display_name = cand;
        notes.push(format!(
            "suffixed DefaultName to \"{display_name}\" to avoid shadowing existing UT2004 roster"
        ));
    }

    let mut stock_info = ut2004_root
        .map(|r| stock_content(r, stock_baseline, stock_baseline))
        .unwrap_or_default();
    let is_fem = guess_female(&output.character.name, &output.character.mesh.skeleton)
        || guess_female(&package_name, &output.character.mesh.skeleton);
    if stock_info.portrait.is_none() {
        let baseline_fem =
            stock_baseline.is_some_and(|s| s.to_ascii_lowercase().contains("female"));
        stock_info.portrait = Some(if baseline_fem || is_fem {
            "PlayerPictures.cMercFemaleAA".into()
        } else {
            "PlayerPictures.cMercMaleAD".into()
        });
    }

    let mut closure = match source_closure {
        Some(src) => {
            let mut c = CharacterClosure::new(src.source.clone(), output.character);
            c.textures = src.textures.clone();
            c.materials = src.materials.clone();
            c.normal_textures = src.normal_textures.clone();
            c.emissive_textures = src.emissive_textures.clone();
            c.reflections = src.reflections.clone();
            c
        }
        None => {
            let src = output
                .character
                .source
                .clone()
                .unwrap_or(CharacterSource::ActorXPsk {
                    path: output.source_name.clone(),
                });
            CharacterClosure::new(src, output.character)
        }
    };

    let mut team_paths = team_search_paths.to_vec();
    if let Some(root) = ut2004_root {
        team_paths.push(root.join("Textures").join("PlayerSkins.utx"));
    }
    let search = TextureSearch::new(team_paths);
    let mut team = Vec::new();
    for (slot, name) in slot_texture_names(&closure).into_iter().enumerate() {
        let Some(name) = name.filter(|n| !n.starts_with('<')) else {
            continue;
        };
        let own = closure.textures.get(slot).and_then(Option::as_ref);
        if let Some(t) = resolve_team_skin(&name, own, &search) {
            team.push(SlotTeamSkins {
                slot,
                teams: t.teams,
                neutral: t.neutral,
            });
        }
    }
    if team.is_empty() && closure.textures.iter().any(Option::is_some) {
        notes.push(
            "no team skins found in the source; red/blue/green/gold fall back to the neutral skin"
                .into(),
        );
    }

    // Precision ports are already baked into 1:1 UT2004 pawn space, so emit
    // explicit `#exec MESH ORIGIN` + `#exec MESH SCALE X=1 Y=1 Z=1` directives.
    // Without `#exec MESH SCALE`, UT2004's `ucc make` leaves `MeshScale=(0,0,0)`.
    closure.character.mesh.legacy_placement = Some(crate::ir::mesh::LegacyMeshPlacement {
        origin: [0.0; 3],
        rotation: [0; 3],
        scale: [1.0; 3],
    });

    for seq in &mut closure.character.animations {
        super::port::filter_notifies(seq);
    }
    let mut files = character_files_with_team(&closure, &package_name, None, &stock_info, &team)?;

    inject_precision_attach_names(
        &mut files,
        &package_name,
        &closure.character.mesh,
        output.weapon_grip_solved,
        &mut notes,
    );

    let upl_path = PathBuf::from(format!("System/{package_name}.upl"));
    super::port::add_extra_team_skins(&mut files, &package_name, &upl_path, &mut notes);
    update_precision_upl_and_ragdoll(
        &mut files,
        &package_name,
        &display_name,
        &upl_path,
        &closure.character,
        is_fem,
        ut2004_root,
        &stock_names,
        &mut notes,
    );

    let verification = stock_character.map(|stock_ch| {
        let subj_rig = Rig::new(&closure.character.mesh);
        let stock_rig = Rig::new(&stock_ch.mesh);
        verify_character_against_stock(
            &display_name,
            &subj_rig,
            &closure.character.animations,
            stock_baseline.unwrap_or(&stock_ch.name),
            &stock_rig,
            &stock_ch.animations,
            &VerifyThresholds::default(),
        )
    });

    let summary = PrecisionStageSummary {
        engine: output.engine,
        source_name: output.source_name,
        mode_used: output.mode_used,
        package_name,
        display_name,
        stock_baseline: stock_baseline.map(String::from),
        scale_applied: output.scale_applied,
        folded_bones: output.folded_bones,
        retargeted_clips: output.retargeted_clips,
        weapon_grip_solved: output.weapon_grip_solved,
        precision_report: output.report,
        verification,
        notes,
    };

    let json_bytes = serde_json::to_vec_pretty(&summary).map_err(|e| ParseError::InvalidData {
        offset: 0,
        message: format!("serialize port_report.json: {e}"),
    })?;
    files.insert(PathBuf::from("port_report.json"), json_bytes);

    Ok(PrecisionStageOutput {
        summary,
        files,
        character: closure.character,
    })
}

pub(super) fn is_safe_uc_bone_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ' ' | '.' | '-'))
}

fn inject_precision_attach_names(
    files: &mut HashMap<PathBuf, Vec<u8>>,
    package_name: &str,
    mesh: &IrSkeletalMesh,
    weapon_grip_solved: bool,
    notes: &mut Vec<String>,
) {
    let uc_path = PathBuf::from(format!("{package_name}/Classes/{package_name}.uc"));
    let Some(uc_bytes) = files.get_mut(&uc_path) else {
        return;
    };

    let skel = &mesh.skeleton;
    let mesh_name = format!("{package_name}Mesh");
    let mut attach_lines: Vec<String> = Vec::new();
    let mut tagged: Vec<&'static str> = Vec::new();

    if let Some(wb_idx) = find_weapon_bone_idx(mesh) {
        let wb_name = &skel.bones[wb_idx].name;
        if is_safe_uc_bone_name(wb_name) {
            let is_stock_aligned_socket = weapon_grip_solved
                && (wb_name.eq_ignore_ascii_case("ut_righthand")
                    || wb_name.eq_ignore_ascii_case("Bone_weapon"));
            let rot_suffix = if is_stock_aligned_socket {
                " YAW=128 PITCH=64 ROLL=64 X=0 Y=0 Z=0"
            } else {
                ""
            };
            attach_lines.push(format!(
                "#exec MESH ATTACHNAME MESH={mesh_name} BONE=\"{wb_name}\" TAG=\"righthand\"{rot_suffix}"
            ));
            tagged.push("righthand");
        } else {
            notes.push(format!(
                "skipped unsafe ATTACHNAME bone `{wb_name}` for TAG=\"righthand\""
            ));
        }
    }

    use CanonicalBone::*;
    let rig = Rig::new(mesh);
    let map = crate::mixer::rig::RigMap::build(skel, &HashMap::new());
    let joint = |bone| map.landmarks.get(&bone).copied();
    let body = |role: &str, bone| find_joint(&rig, role).or_else(|| joint(bone));
    for (tag, index) in [
        ("head", joint(Head).or_else(|| find_joint(&rig, "head"))),
        ("back", joint(Chest).or_else(|| joint(Spine))),
        ("bip01 l hand", body("lhand", LeftHand)),
        ("lfoot", body("lfoot", LeftFoot)),
        ("rfoot", body("rfoot", RightFoot)),
        ("lshoulder", joint(LeftClavicle)),
        ("rshoulder", joint(RightClavicle)),
        ("spine", rig.bone("Bip01 Spine1").or_else(|| joint(Spine))),
        ("lthigh", joint(LeftThigh)),
        ("rthigh", joint(RightThigh)),
        ("lfarm", body("lelbow", LeftForearm)),
        ("rfarm", body("relbow", RightForearm)),
    ] {
        let Some(idx) = index else { continue };
        let bone = &skel.bones[idx].name;
        if !is_safe_uc_bone_name(bone) {
            notes.push(format!(
                "skipped unsafe ATTACHNAME bone `{bone}` for TAG=\"{tag}\""
            ));
            continue;
        }
        attach_lines.push(format!(
            "#exec MESH ATTACHNAME MESH={mesh_name} BONE=\"{bone}\" TAG=\"{tag}\""
        ));
        tagged.push(tag);
    }

    if attach_lines.is_empty() {
        return;
    }

    let mut attach_block = String::new();
    for line in &attach_lines {
        let _ = writeln!(attach_block, "{line}");
    }
    let uc_text = String::from_utf8_lossy(uc_bytes).into_owned();
    let updated = insert_attach_block_in_uc(&uc_text, &attach_block, notes);
    *uc_bytes = updated.into_bytes();
    notes.push(format!(
        "injected #exec MESH ATTACHNAME tags ({})",
        tagged.join(", ")
    ));
}

fn insert_attach_block_in_uc(uc_text: &str, attach_block: &str, notes: &mut Vec<String>) -> String {
    let mut offset = 0usize;
    let mut default_props_at: Option<usize> = None;
    for line in uc_text.split_inclusive('\n') {
        let trimmed_low = line.trim_start().to_ascii_lowercase();
        if trimmed_low.starts_with("#exec mesh modelimport") {
            let insert_at = offset + line.len();
            let sep = if line.ends_with('\n') { "" } else { "\n" };
            return format!(
                "{}{sep}{attach_block}{}",
                &uc_text[..insert_at],
                &uc_text[insert_at..]
            );
        }
        if default_props_at.is_none()
            && (trimmed_low == "defaultproperties"
                || trimmed_low.starts_with("defaultproperties ")
                || trimmed_low.starts_with("defaultproperties\r")
                || trimmed_low.starts_with("defaultproperties\n")
                || trimmed_low.starts_with("defaultproperties{"))
        {
            default_props_at = Some(offset);
        }
        offset += line.len();
    }

    if let Some(dp_at) = default_props_at {
        notes.push(
            "inserted #exec MESH ATTACHNAME lines before defaultproperties (#exec MESH MODELIMPORT missing)"
                .into(),
        );
        return format!("{}{attach_block}{}", &uc_text[..dp_at], &uc_text[dp_at..]);
    }

    notes.push(
        "appended #exec MESH ATTACHNAME lines at end of .uc (#exec MESH MODELIMPORT missing)"
            .into(),
    );
    let sep = if uc_text.is_empty() || uc_text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    format!("{uc_text}{sep}{attach_block}")
}

#[allow(clippy::too_many_arguments)]
fn update_precision_upl_and_ragdoll(
    files: &mut HashMap<PathBuf, Vec<u8>>,
    package_name: &str,
    display_name: &str,
    upl_path: &Path,
    character: &IrCharacter,
    is_fem: bool,
    ut2004_root: Option<&Path>,
    stock_names: &HashSet<String>,
    notes: &mut Vec<String>,
) {
    if display_name != package_name {
        if let Some(upl_bytes) = files.get_mut(upl_path) {
            let text = String::from_utf8_lossy(upl_bytes).replace(
                &format!("DefaultName=\"{package_name}\""),
                &format!("DefaultName=\"{display_name}\""),
            );
            *upl_bytes = text.into_bytes();
        }
    }

    if is_fem {
        if let Some(upl_bytes) = files.get_mut(upl_path) {
            let text = String::from_utf8_lossy(upl_bytes).replace("Sex=Male", "Sex=Female");
            *upl_bytes = text.into_bytes();
        }
    }

    if let Some(root) = ut2004_root {
        // An earlier build of this package may be installed: leave its own
        // ragdoll out, so it is built again together with its Species guard.
        let mut rags = super::ragdoll::installed(root);
        rags.retain(|r| !r.is_own_of(package_name));
        let psk = files
            .get(&PathBuf::from(format!(
                "{package_name}/Models/{package_name}.psk"
            )))
            .cloned()
            .unwrap_or_default();
        let bones: Vec<String> = character
            .mesh
            .skeleton
            .bones
            .iter()
            .map(|b| b.name.clone())
            .collect();
        if rags.is_empty() {
            if files.contains_key(upl_path) {
                if has_stock_bip01_ragdoll_bones(&bones) {
                    notes.push(
                        "no KarmaData/*.ka found in ut2004_root; skeleton retains stock Bip01 ragdoll bones"
                            .into(),
                    );
                } else {
                    try_emit_auto_ragdoll(
                        files,
                        upl_path,
                        package_name,
                        &psk,
                        "no KarmaData/*.ka found in ut2004_root and skeleton lacks stock Bip01 ragdoll bones",
                        notes,
                    );
                }
            }
        } else if let Some(text) = files
            .get(upl_path)
            .map(|b| String::from_utf8_lossy(b).into_owned())
        {
            let current = text
                .split("Ragdoll=")
                .nth(1)
                .and_then(|t| t.split([',', ')']).next())
                .map(str::to_string);
            let base_species = text
                .split("Species=")
                .nth(1)
                .and_then(|t| t.split(',').next())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            let default_rag = if base_species.ends_with("species_bot") {
                "Bot2"
            } else if text.contains("Sex=Female") {
                "Female2"
            } else {
                "Male2"
            };
            let mut prefer: Vec<&str> = Vec::new();
            if let Some(ref c) = current {
                prefer.push(c.as_str());
            }
            prefer.extend([default_rag, "Female2", "Male2"]);
            let chosen = super::ragdoll::choose(&rags, &bones, &prefer);
            match chosen {
                Some(r)
                    if current.is_none() && r.name == default_rag && default_rag != "Female2" => {}
                Some(r) if current.as_deref() != Some(r.name.as_str()) => {
                    let new = match &current {
                        Some(c) => {
                            text.replace(&format!("Ragdoll={c}"), &format!("Ragdoll={}", r.name))
                        }
                        None => text.replace(",Menu=", &format!(",Ragdoll={},Menu=", r.name)),
                    };
                    if let Some(upl_bytes) = files.get_mut(upl_path) {
                        *upl_bytes = new.into_bytes();
                    }
                    notes.push(format!(
                        "ragdoll {} ({}): the mesh has every bone it drives",
                        r.name, r.file
                    ));
                }
                Some(_) => {}
                None => {
                    let why = prefer
                        .iter()
                        .map(|p| {
                            format!(
                                "{p} lacks {}",
                                super::ragdoll::missing(&rags, &bones, p).join("/")
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("; ");
                    try_emit_auto_ragdoll(
                        files,
                        upl_path,
                        package_name,
                        &psk,
                        &format!("no installed Karma ragdoll fits this skeleton ({why})"),
                        notes,
                    );
                }
            }
            if let Some(r) = chosen {
                super::port::guard_installed_ragdoll(files, package_name, upl_path, r);
            }
        }
    }

    let upl_recs = files
        .get(upl_path)
        .map(|b| parse_upl(&String::from_utf8_lossy(b)))
        .unwrap_or_default();
    let upl_audit = audit_upl(&upl_recs, stock_names);
    if !upl_audit.is_clean() {
        for err in &upl_audit.menu_lock_errors {
            notes.push(format!("upl warning: {err}"));
        }
        for err in &upl_audit.stock_collisions {
            notes.push(format!("upl warning: {err}"));
        }
        for err in &upl_audit.duplicate_names {
            notes.push(format!("upl warning: duplicate DefaultName {err}"));
        }
    }
}

fn has_stock_bip01_ragdoll_bones(bones: &[String]) -> bool {
    const STOCK_BONES: &[&str] = &[
        "bip01 pelvis",
        "bip01 spine",
        "bip01 head",
        "bip01 l upperarm",
        "bip01 l forearm",
        "bip01 r upperarm",
        "bip01 r forearm",
        "bip01 l thigh",
        "bip01 l calf",
        "bip01 r thigh",
        "bip01 r calf",
    ];
    let have: HashSet<String> = bones.iter().map(|b| b.to_ascii_lowercase()).collect();
    STOCK_BONES.iter().all(|b| have.contains(*b))
}

fn try_emit_auto_ragdoll(
    files: &mut HashMap<PathBuf, Vec<u8>>,
    upl_path: &Path,
    package_name: &str,
    psk: &[u8],
    reason: &str,
    notes: &mut Vec<String>,
) {
    match super::ka::auto_ragdoll(&super::ka::psk_bones(psk), package_name, 1.0) {
        Ok(fitted) => {
            notes.push(reason.to_string());
            super::port::write_ragdoll(
                files,
                package_name,
                upl_path,
                fitted,
                "its own skeleton",
                notes,
            );
        }
        Err(e) => notes.push(format!(
            "warning: {reason} and none could be built ({e}); UT2004 may close on ragdoll death"
        )),
    }
}

fn load_stock_upl_names(ut2004_root: &Path, self_upl_name: &str) -> HashSet<String> {
    let mut names = HashSet::new();
    let sys = ut2004_root.join("System");
    let mut upl_files: Vec<PathBuf> = std::fs::read_dir(&sys)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("upl"))
                && p.file_name()
                    .and_then(|f| f.to_str())
                    .is_some_and(|f| !f.eq_ignore_ascii_case(self_upl_name))
        })
        .collect();
    upl_files.sort();
    for path in upl_files {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for rec in parse_upl(&text) {
            let n = rec.name();
            if !n.is_empty() {
                names.insert(n.to_ascii_lowercase());
            }
        }
    }
    names
}

fn resolve_port_mode(
    requested: PrecisionPortMode,
    engine: PrecisionSourceEngine,
    source: &IrCharacter,
) -> PrecisionPortMode {
    match requested {
        PrecisionPortMode::RebindToTarget => PrecisionPortMode::RebindToTarget,
        PrecisionPortMode::PreserveSourceRig => PrecisionPortMode::PreserveSourceRig,
        PrecisionPortMode::Auto => match engine {
            PrecisionSourceEngine::Ue1 => {
                if has_ut2004_core_clips(&source.animations) {
                    PrecisionPortMode::PreserveSourceRig
                } else {
                    PrecisionPortMode::RebindToTarget
                }
            }
            PrecisionSourceEngine::Ue2 | PrecisionSourceEngine::Ue3 => {
                PrecisionPortMode::PreserveSourceRig
            }
            PrecisionSourceEngine::Ue4 | PrecisionSourceEngine::Ue5 => {
                if source.animations.len() < 6 {
                    PrecisionPortMode::RebindToTarget
                } else {
                    PrecisionPortMode::PreserveSourceRig
                }
            }
        },
    }
}

fn has_ut2004_core_clips(anims: &[IrAnimSequence]) -> bool {
    let mut hits = 0usize;
    for slot in [
        "Idle_Rifle",
        "Idle_Rest",
        "RunF",
        "RunB",
        "WalkF",
        "Vehicle_Driving",
    ] {
        if anims.iter().any(|a| a.name.eq_ignore_ascii_case(slot)) {
            hits += 1;
        }
    }
    hits >= 4
}

/// Every reader hands over Standard rotations. Guessing from the mesh fails
/// on loose heads and armour plates, which lie far from most bones.
fn to_legacy_unreal(ch: &mut IrCharacter) {
    convert_skeleton_to_legacy_unreal(
        &mut ch.skeleton,
        &mut ch.animations,
        SkeletonConvention::Standard,
    );
    ch.sync_mesh_skeleton();
}

fn port_mode_b1(
    source: &IrCharacter,
    stock_norm: &IrCharacter,
    selected_stock_anims: &[IrAnimSequence],
    baseline: &StockBaseline,
    config: &PrecisionPortConfig,
) -> Result<(IrCharacter, f32, usize, usize, bool)> {
    let mut src = normalize_to_pawn_space(source);
    to_legacy_unreal(&mut src);

    let rebind_opts = RebindOptions {
        max_influences: config.max_influences.clamp(1, 8),
        target_height: None,
        target_floor_z: None,
        weld_eps: 1e-4,
        enforce_lr_guard: true,
    };

    let res = rebind_mesh_with_conventions(
        &src.mesh,
        &src.skeleton,
        SkeletonConvention::LegacyUnreal,
        &stock_norm.skeleton,
        SkeletonConvention::LegacyUnreal,
        &rebind_opts,
    )?;

    let mut out = IrCharacter::new(src.name.clone());
    out.source = src.source.clone();
    out.skeleton = res.mesh.skeleton.clone();
    out.mesh = res.mesh;
    out.animations = selected_stock_anims
        .iter()
        .map(|seq| {
            let mut s = seq.clone();
            for tr in &mut s.tracks {
                enforce_quat_continuity(&mut tr.rotations);
            }
            if is_loop_slot(&s.name) {
                close_sequence_loops(&mut s);
            }
            s
        })
        .collect();
    out.sync_mesh_skeleton();

    let post_scale = calibrate_idle_height_and_floor(&mut out, baseline.height, baseline.floor_z);
    apply_limb_ik_pass(
        &mut out,
        stock_norm,
        baseline.height,
        baseline.floor_z,
        config.distribute_twist_ratio,
        false,
    );
    let weapon_grip_solved =
        ensure_weapon_grip_bone(&mut out, baseline.weapon_rotation, baseline.weapon_offset);

    Ok((
        out,
        res.scale_applied * post_scale,
        res.folded_bones,
        selected_stock_anims.len(),
        weapon_grip_solved,
    ))
}

fn port_mode_b2(
    source: &IrCharacter,
    stock_norm: &IrCharacter,
    selected_stock_anims: &[IrAnimSequence],
    baseline: &StockBaseline,
    config: &PrecisionPortConfig,
) -> Result<(IrCharacter, f32, usize, usize, bool)> {
    let mut src = normalize_to_pawn_space(source);
    to_legacy_unreal(&mut src);
    sanitize_mesh_seams_and_lr(&mut src.mesh, config.max_influences.clamp(1, 8), 1e-4, true)?;
    src.sync_mesh_skeleton();

    let scale_applied = align_source_character_to_stock(
        &mut src,
        stock_norm,
        baseline.height,
        baseline.floor_z,
        baseline.center_xy,
    );

    let mut retargeted = Vec::with_capacity(selected_stock_anims.len());
    for seq in selected_stock_anims {
        let opts = MotionFitOptions {
            distribute_twist_ratio: config.distribute_twist_ratio.clamp(0.0, 1.0),
            enforce_loop_closure: is_loop_slot(&seq.name),
            target_convention: SkeletonConvention::LegacyUnreal,
        };
        let clip = retarget_animation_precision(
            &stock_norm.skeleton,
            SkeletonConvention::LegacyUnreal,
            seq,
            &src.skeleton,
            SkeletonConvention::LegacyUnreal,
            &opts,
        );
        retargeted.push(clip);
    }

    src.animations = retargeted;
    src.sync_mesh_skeleton();

    let post_scale = calibrate_idle_height_and_floor(&mut src, baseline.height, baseline.floor_z);
    // Re-weld seam positions & bone weights after final scaling so sub-1e-4 UV
    // seam quantization in UE2/UE3 source meshes closes to 0.000000 UU.
    weld_mesh_seam_positions(&mut src.mesh, 1e-4)?;
    sanitize_mesh_seams_and_lr(&mut src.mesh, config.max_influences.clamp(1, 8), 1e-4, true)?;
    src.sync_mesh_skeleton();
    apply_limb_ik_pass(
        &mut src,
        stock_norm,
        baseline.height,
        baseline.floor_z,
        config.distribute_twist_ratio,
        true,
    );
    let weapon_grip_solved =
        ensure_weapon_grip_bone(&mut src, baseline.weapon_rotation, baseline.weapon_offset);

    let retargeted_clips = src.animations.len();
    Ok((
        src,
        scale_applied * post_scale,
        0,
        retargeted_clips,
        weapon_grip_solved,
    ))
}

/// Calibrate uniform scale and vertical floor alignment on the posed idle slot
/// so `Idle_Rifle` / `Idle_Rest` matches `stock_height` and `stock_floor_z`,
/// and re-ground all locomotion loops smoothly onto `stock_floor_z`.
fn calibrate_idle_height_and_floor(
    ch: &mut IrCharacter,
    stock_height: f32,
    stock_floor_z: f32,
) -> f32 {
    let idle = find_anim_ci(&ch.animations, "Idle_Rifle")
        .or_else(|| find_anim_ci(&ch.animations, "Idle_Rest"))
        .or_else(|| ch.animations.first());
    let bind_g = eval_world_bind_transforms(&ch.skeleton, SkeletonConvention::LegacyUnreal);
    let pose_g = match idle {
        Some(seq) => {
            eval_world_frame_transforms(&ch.skeleton, seq, 0, SkeletonConvention::LegacyUnreal)
        }
        None => bind_g.clone(),
    };
    let pts = eval_lbs_mesh(&ch.mesh, &bind_g, &pose_g);
    let (_, hi) = mesh_bounds(&pts);
    let fz = measure_floor_z(&pts);
    let h = (hi[2] - fz).max(1e-3);
    let s_fix = (stock_height / h).clamp(0.25, 4.0);
    let dz = stock_floor_z - s_fix * fz;
    if (s_fix - 1.0).abs() > 1e-4 || dz.abs() > 1e-4 {
        apply_similarity_to_character(ch, s_fix, &MAT3_IDENTITY, QUAT_IDENTITY, [0.0, 0.0, dz]);
    }
    let mesh_snap = ch.mesh.clone();
    for seq in &mut ch.animations {
        if is_grounded_slot(&seq.name) {
            ground_sequence_to_floor(&mesh_snap, seq, stock_floor_z);
        }
    }
    s_fix
}

struct LimbIkRig<'a> {
    skel: &'a crate::ir::IrSkeleton,
    stock_skel: &'a crate::ir::IrSkeleton,
    ctx: LimbIkContext,
    s_pelvis: usize,
    r_pelvis: usize,
    pelvis_root: usize,
    s_rarm: Option<(usize, usize, usize)>,
    s_larm: Option<(usize, usize, usize)>,
    r_rarm: Option<(usize, usize, usize)>,
    r_larm: Option<(usize, usize, usize)>,
    s_rleg: Option<(usize, usize, usize)>,
    s_lleg: Option<(usize, usize, usize)>,
    r_rleg: Option<(usize, usize, usize)>,
    r_lleg: Option<(usize, usize, usize)>,
    s_rclav: Option<usize>,
    s_lclav: Option<usize>,
    k: f32,
    twist_ratio: f32,
}

/// Apply constant-bone-length analytical two-bone IK to weapon-hold clips
/// (`Idle_Rifle` and armed idle/aim clips) and `Vehicle_Driving` so hand/foot
/// targets match stock UT2004 cleanly, then restore quaternion continuity, loop
/// closure, and floor grounding.
fn apply_limb_ik_pass(
    ch: &mut IrCharacter,
    stock: &IrCharacter,
    stock_height: f32,
    stock_floor_z: f32,
    distribute_twist_ratio: f32,
    include_vehicle: bool,
) {
    let n_bones = ch.skeleton.bones.len();
    if n_bones == 0 || ch.animations.is_empty() {
        return;
    }

    let subj_collapse = build_collapse_map(&ch.skeleton, &ch.skeleton);
    let stock_collapse = build_collapse_map(&stock.skeleton, &stock.skeleton);
    let (Some(&s_pelvis), Some(&r_pelvis)) = (
        subj_collapse.src_rig.landmarks.get(&CanonicalBone::Pelvis),
        stock_collapse.src_rig.landmarks.get(&CanonicalBone::Pelvis),
    ) else {
        return;
    };

    let subj_h = measure_posed_idle_height(ch)
        .unwrap_or(stock_height)
        .max(1.0);
    let ctx = LimbIkContext::new(&ch.skeleton, SkeletonConvention::LegacyUnreal);

    let chain_of = |rig: &crate::mixer::rig::RigMap,
                    u: CanonicalBone,
                    m: CanonicalBone,
                    e: CanonicalBone|
     -> Option<(usize, usize, usize)> {
        Some((
            *rig.landmarks.get(&u)?,
            *rig.landmarks.get(&m)?,
            *rig.landmarks.get(&e)?,
        ))
    };

    let mut pelvis_root = s_pelvis;
    while let Some(p) = ctx.parents[pelvis_root] {
        pelvis_root = p;
    }

    let ik_rig = LimbIkRig {
        skel: &ch.skeleton,
        stock_skel: &stock.skeleton,
        ctx,
        s_pelvis,
        r_pelvis,
        pelvis_root,
        s_rarm: chain_of(
            &subj_collapse.src_rig,
            CanonicalBone::RightUpperArm,
            CanonicalBone::RightForearm,
            CanonicalBone::RightHand,
        ),
        s_larm: chain_of(
            &subj_collapse.src_rig,
            CanonicalBone::LeftUpperArm,
            CanonicalBone::LeftForearm,
            CanonicalBone::LeftHand,
        ),
        r_rarm: chain_of(
            &stock_collapse.src_rig,
            CanonicalBone::RightUpperArm,
            CanonicalBone::RightForearm,
            CanonicalBone::RightHand,
        ),
        r_larm: chain_of(
            &stock_collapse.src_rig,
            CanonicalBone::LeftUpperArm,
            CanonicalBone::LeftForearm,
            CanonicalBone::LeftHand,
        ),
        s_rleg: chain_of(
            &subj_collapse.src_rig,
            CanonicalBone::RightThigh,
            CanonicalBone::RightCalf,
            CanonicalBone::RightFoot,
        ),
        s_lleg: chain_of(
            &subj_collapse.src_rig,
            CanonicalBone::LeftThigh,
            CanonicalBone::LeftCalf,
            CanonicalBone::LeftFoot,
        ),
        r_rleg: chain_of(
            &stock_collapse.src_rig,
            CanonicalBone::RightThigh,
            CanonicalBone::RightCalf,
            CanonicalBone::RightFoot,
        ),
        r_lleg: chain_of(
            &stock_collapse.src_rig,
            CanonicalBone::LeftThigh,
            CanonicalBone::LeftCalf,
            CanonicalBone::LeftFoot,
        ),
        s_rclav: subj_collapse
            .src_rig
            .landmarks
            .get(&CanonicalBone::RightClavicle)
            .copied(),
        s_lclav: subj_collapse
            .src_rig
            .landmarks
            .get(&CanonicalBone::LeftClavicle)
            .copied(),
        k: subj_h / stock_height.max(1.0),
        twist_ratio: distribute_twist_ratio.clamp(0.0, 1.0),
    };

    let mesh_snap = ch.mesh.clone();

    for seq in &mut ch.animations {
        let is_weapon = is_weapon_hold_slot(&seq.name);
        let is_vehicle = include_vehicle && seq.name.eq_ignore_ascii_case("Vehicle_Driving");
        if !is_weapon && !is_vehicle {
            continue;
        }
        let Some(stock_seq) = find_anim_ci(&stock.animations, &seq.name) else {
            continue;
        };

        let n_frames = seq.num_frames.max(1) as usize;
        let r_frames = stock_seq.num_frames.max(1) as usize;
        let rate = if seq.rate.is_finite() && seq.rate > 1e-3 {
            seq.rate
        } else {
            30.0
        };

        let mut frames_locals: Vec<Vec<([f32; 4], [f32; 3])>> = (0..n_frames)
            .map(|f| sample_anim_locals(ik_rig.skel, seq, f))
            .collect();
        let mut modified = false;

        for (f, locals) in frames_locals.iter_mut().enumerate() {
            let sf = if r_frames == n_frames {
                f
            } else if n_frames <= 1 {
                0
            } else {
                ((f * (r_frames - 1)) / (n_frames - 1)).min(r_frames - 1)
            };
            let rg = eval_world_frame_transforms(
                ik_rig.stock_skel,
                stock_seq,
                sf,
                SkeletonConvention::LegacyUnreal,
            );
            if is_vehicle {
                modified |= solve_vehicle_frame_ik(&ik_rig, &rg, locals);
            } else {
                modified |= solve_weapon_frame_ik(&ik_rig, &rg, locals);
            }
        }

        if !modified {
            continue;
        }

        write_ik_frame_tracks(ik_rig.skel, seq, &frames_locals, n_frames, rate);
        for tr in &mut seq.tracks {
            enforce_quat_continuity(&mut tr.rotations);
        }
        if is_loop_slot(&seq.name) {
            close_sequence_loops(seq);
        }
        if is_grounded_slot(&seq.name) {
            ground_sequence_to_floor(&mesh_snap, seq, stock_floor_z);
        }
    }
    ch.sync_mesh_skeleton();
}

fn solve_vehicle_frame_ik(
    rig: &LimbIkRig<'_>,
    rg: &[Transform3],
    locals: &mut [([f32; 4], [f32; 3])],
) -> bool {
    let r_pelv_pos = rg[rig.r_pelvis].1;
    let mut g =
        eval_world_transforms_with_locals(rig.skel, Some(locals), SkeletonConvention::LegacyUnreal);
    let mut modified = false;

    let dz = r_pelv_pos[2] - g[rig.s_pelvis].1[2];
    if dz.abs() > 1e-4 {
        locals[rig.pelvis_root].1[2] += dz;
        g = eval_world_transforms_with_locals(
            rig.skel,
            Some(locals),
            SkeletonConvention::LegacyUnreal,
        );
        modified = true;
    }
    let s_pelv_pos = g[rig.s_pelvis].1;

    for (s_leg, r_leg) in [(rig.s_rleg, rig.r_rleg), (rig.s_lleg, rig.r_lleg)] {
        let (Some(s_chain), Some((_, rm, re))) = (s_leg, r_leg) else {
            continue;
        };
        let target_foot = vec3_add(
            s_pelv_pos,
            vec3_scale(vec3_sub(rg[re].1, r_pelv_pos), rig.k),
        );
        let target_knee = vec3_add(
            s_pelv_pos,
            vec3_scale(vec3_sub(rg[rm].1, r_pelv_pos), rig.k),
        );
        solve_vehicle_leg_ik(rig, &g, locals, s_chain, target_knee, target_foot);
        g = eval_world_transforms_with_locals(
            rig.skel,
            Some(locals),
            SkeletonConvention::LegacyUnreal,
        );
        modified = true;
    }

    for (clav_opt, s_arm, r_arm) in [
        (rig.s_rclav, rig.s_rarm, rig.r_rarm),
        (rig.s_lclav, rig.s_larm, rig.r_larm),
    ] {
        let (Some(s_chain), Some((_, rm, re))) = (s_arm, r_arm) else {
            continue;
        };
        let target_hand = vec3_add(
            s_pelv_pos,
            vec3_scale(vec3_sub(rg[re].1, r_pelv_pos), rig.k),
        );
        let target_elbow = vec3_add(
            s_pelv_pos,
            vec3_scale(vec3_sub(rg[rm].1, r_pelv_pos), rig.k),
        );
        solve_arm_ik_with_clavicle(
            rig,
            locals,
            clav_opt,
            s_chain,
            target_hand,
            target_elbow,
            20.0,
            true,
            true,
        );
        modified = true;
    }

    modified
}

#[allow(clippy::too_many_arguments)]
fn solve_arm_ik_with_clavicle(
    rig: &LimbIkRig<'_>,
    locals: &mut [([f32; 4], [f32; 3])],
    clav_opt: Option<usize>,
    arm_chain: (usize, usize, usize),
    target_hand: [f32; 3],
    target_elbow: [f32; 3],
    max_clav_deg: f32,
    clamp_pole_down: bool,
    force_hint: bool,
) {
    let (su, sm, se) = arm_chain;
    if !is_descendant_of(sm, su, &rig.ctx.parents) || !is_descendant_of(se, sm, &rig.ctx.parents) {
        return;
    }
    if let Some(clav) = clav_opt.filter(|&c| is_descendant_of(su, c, &rig.ctx.parents)) {
        reach_clavicle_toward_target(
            rig.skel,
            &rig.ctx.parents,
            locals,
            clav,
            su,
            sm,
            se,
            target_hand,
            max_clav_deg,
        );
    }
    let g =
        eval_world_transforms_with_locals(rig.skel, Some(locals), SkeletonConvention::LegacyUnreal);
    let mut pole = vec3_sub(
        target_elbow,
        vec3_scale(vec3_add(g[su].1, target_hand), 0.5),
    );
    if clamp_pole_down {
        pole[2] = pole[2].min(-2.0);
    }
    let prefer = force_hint || existing_bend_opposes_hint(g[su].1, g[sm].1, g[se].1, pole);
    solve_two_bone_limb_ik_with_context(
        rig.skel,
        SkeletonConvention::LegacyUnreal,
        &rig.ctx,
        locals,
        su,
        sm,
        se,
        target_hand,
        Some(pole),
        prefer,
        rig.twist_ratio,
    );
}

fn solve_vehicle_leg_ik(
    rig: &LimbIkRig<'_>,
    g: &[Transform3],
    locals: &mut [([f32; 4], [f32; 3])],
    chain: (usize, usize, usize),
    target_knee: [f32; 3],
    target_foot: [f32; 3],
) {
    let (su, sm, se) = chain;
    let p_hip = g[su].1;
    let l1 = vec3_dist(g[sm].1, p_hip);
    let l2 = vec3_dist(g[se].1, g[sm].1);

    let mut probe = locals.to_vec();
    let pole_init = vec3_sub(target_knee, vec3_scale(vec3_add(p_hip, target_foot), 0.5));
    solve_two_bone_limb_ik_with_context(
        rig.skel,
        SkeletonConvention::LegacyUnreal,
        &rig.ctx,
        &mut probe,
        su,
        sm,
        se,
        target_foot,
        Some(pole_init),
        true,
        rig.twist_ratio,
    );
    let g_probe =
        eval_world_transforms_with_locals(rig.skel, Some(&probe), SkeletonConvention::LegacyUnreal);
    let kb = g_probe[sm].1;

    let mut best_target = target_foot;
    let mut best_pole = pole_init;
    if let (Some(da), Some(db)) = (
        vec3_normalize(vec3_sub(target_knee, p_hip)),
        vec3_normalize(vec3_sub(kb, p_hip)),
    ) {
        if l1 > 1e-3 && l2 > 1e-3 {
            let mut best_cost = f32::INFINITY;
            for i in 0..=20 {
                let t = i as f32 / 20.0;
                let Some(dir) =
                    vec3_normalize(vec3_add(vec3_scale(da, 1.0 - t), vec3_scale(db, t)))
                else {
                    continue;
                };
                let kn = vec3_add(p_hip, vec3_scale(dir, l1));
                let Some(sd) = vec3_normalize(vec3_sub(target_foot, kn)) else {
                    continue;
                };
                let fo = vec3_add(kn, vec3_scale(sd, l2));
                let cost = vec3_dist(kn, target_knee) + vec3_dist(fo, target_foot);
                if cost < best_cost {
                    best_cost = cost;
                    best_target = fo;
                    best_pole = vec3_sub(kn, vec3_scale(vec3_add(p_hip, fo), 0.5));
                }
            }
        }
    }

    solve_two_bone_limb_ik_with_context(
        rig.skel,
        SkeletonConvention::LegacyUnreal,
        &rig.ctx,
        locals,
        su,
        sm,
        se,
        best_target,
        Some(best_pole),
        true,
        rig.twist_ratio,
    );
}

fn solve_weapon_frame_ik(
    rig: &LimbIkRig<'_>,
    rg: &[Transform3],
    locals: &mut [([f32; 4], [f32; 3])],
) -> bool {
    let (Some(r_chain), Some((_, r_rm, r_re))) = (rig.s_rarm, rig.r_rarm) else {
        return false;
    };
    let r_pelv_pos = rg[rig.r_pelvis].1;
    let g =
        eval_world_transforms_with_locals(rig.skel, Some(locals), SkeletonConvention::LegacyUnreal);
    let s_pelv_pos = g[rig.s_pelvis].1;

    let target_rhand = vec3_add(
        s_pelv_pos,
        vec3_scale(vec3_sub(rg[r_re].1, r_pelv_pos), rig.k),
    );
    let target_relbow = vec3_add(
        s_pelv_pos,
        vec3_scale(vec3_sub(rg[r_rm].1, r_pelv_pos), rig.k),
    );
    solve_arm_ik_with_clavicle(
        rig,
        locals,
        rig.s_rclav,
        r_chain,
        target_rhand,
        target_relbow,
        25.0,
        false,
        false,
    );

    if let (Some(l_chain), Some((_, r_lm, r_le))) = (rig.s_larm, rig.r_larm) {
        let g_after_r = eval_world_transforms_with_locals(
            rig.skel,
            Some(locals),
            SkeletonConvention::LegacyUnreal,
        );
        let solved_rhand = g_after_r[r_chain.2].1;
        let target_lhand = vec3_add(
            solved_rhand,
            vec3_scale(vec3_sub(rg[r_le].1, rg[r_re].1), rig.k),
        );
        let target_lelbow = vec3_add(
            s_pelv_pos,
            vec3_scale(vec3_sub(rg[r_lm].1, r_pelv_pos), rig.k),
        );
        solve_arm_ik_with_clavicle(
            rig,
            locals,
            rig.s_lclav,
            l_chain,
            target_lhand,
            target_lelbow,
            25.0,
            false,
            false,
        );
    }

    true
}

fn write_ik_frame_tracks(
    skel: &crate::ir::IrSkeleton,
    seq: &mut IrAnimSequence,
    frames_locals: &[Vec<([f32; 4], [f32; 3])>],
    n_frames: usize,
    rate: f32,
) {
    let times: Vec<f32> = (0..n_frames).map(|f| f as f32 / rate).collect();
    let orig_locals: Vec<Vec<([f32; 4], [f32; 3])>> = (0..n_frames)
        .map(|f| sample_anim_locals(skel, seq, f))
        .collect();

    for b in 0..skel.bones.len() {
        let rot_changed = (0..n_frames)
            .any(|f| quat_angle_deg(orig_locals[f][b].0, frames_locals[f][b].0) > 1e-3);
        let trans_changed =
            (0..n_frames).any(|f| vec3_dist(orig_locals[f][b].1, frames_locals[f][b].1) > 1e-4);
        if !rot_changed && !trans_changed {
            continue;
        }
        let rots: Vec<[f32; 4]> = frames_locals.iter().map(|l| l[b].0).collect();
        let trans: Vec<[f32; 3]> = frames_locals.iter().map(|l| l[b].1).collect();
        if let Some(tr) = seq.tracks.iter_mut().find(|t| t.bone == b) {
            tr.times = times.clone();
            tr.rotations = rots;
            tr.translations = trans;
        } else {
            seq.tracks.push(IrBoneTrack {
                bone: b,
                times: times.clone(),
                rotations: rots,
                translations: trans,
                scales: Vec::new(),
            });
        }
    }
}

fn measure_posed_idle_height(ch: &IrCharacter) -> Option<f32> {
    let idle = find_anim_ci(&ch.animations, "Idle_Rifle")
        .or_else(|| find_anim_ci(&ch.animations, "Idle_Rest"))
        .or_else(|| ch.animations.first());
    let bind_g = eval_world_bind_transforms(&ch.skeleton, SkeletonConvention::LegacyUnreal);
    let pose_g = match idle {
        Some(seq) => {
            eval_world_frame_transforms(&ch.skeleton, seq, 0, SkeletonConvention::LegacyUnreal)
        }
        None => bind_g.clone(),
    };
    let pts = eval_lbs_mesh(&ch.mesh, &bind_g, &pose_g);
    let (_, hi) = mesh_bounds(&pts);
    let fz = measure_floor_z(&pts);
    let h = hi[2] - fz;
    (h.is_finite() && h > 1.0).then_some(h)
}

fn existing_bend_opposes_hint(
    p_root: [f32; 3],
    p_mid: [f32; 3],
    p_end: [f32; 3],
    hint: [f32; 3],
) -> bool {
    let a = vec3_sub(p_mid, p_root);
    let c = vec3_sub(p_end, p_root);
    let n = vec3_cross(a, c);
    if vec3_len(n) <= 0.02 * vec3_len(a) * vec3_len(vec3_sub(p_end, p_mid)) {
        return true;
    }
    let Some(u) = vec3_normalize(c) else {
        return true;
    };
    let pole_cur = vec3_sub(a, vec3_scale(u, vec3_dot(a, u)));
    let hint_perp = vec3_sub(hint, vec3_scale(u, vec3_dot(hint, u)));
    let (Some(pc), Some(hp)) = (vec3_normalize(pole_cur), vec3_normalize(hint_perp)) else {
        return false;
    };
    vec3_dot(pc, hp) < -0.2
}

#[allow(clippy::too_many_arguments)]
fn reach_clavicle_toward_target(
    skel: &crate::ir::IrSkeleton,
    parents: &[Option<usize>],
    locals: &mut [([f32; 4], [f32; 3])],
    clav: usize,
    upper: usize,
    lower: usize,
    end: usize,
    target_world: [f32; 3],
    max_deg: f32,
) -> bool {
    let g0 =
        eval_world_transforms_with_locals(skel, Some(locals), SkeletonConvention::LegacyUnreal);
    let l1 = vec3_dist(g0[lower].1, g0[upper].1);
    let l2 = vec3_dist(g0[end].1, g0[lower].1);
    let reach = (l1 + l2) * 0.995;
    if vec3_dist(target_world, g0[upper].1) <= reach {
        return false;
    }

    let q_init = stored_to_local_quat(locals[clav].0, clav, SkeletonConvention::LegacyUnreal);
    let mut moved = false;
    for _ in 0..4 {
        let g =
            eval_world_transforms_with_locals(skel, Some(locals), SkeletonConvention::LegacyUnreal);
        let sh = g[upper].1;
        let d = vec3_dist(target_world, sh);
        let short = d - reach;
        if short <= 0.01 {
            break;
        }
        let Some(dir) = vec3_normalize(vec3_sub(target_world, sh)) else {
            break;
        };
        let cp = g[clav].1;
        let want = vec3_add(sh, vec3_scale(dir, short));
        let r_swing = swing_rotation_mat3(vec3_sub(sh, cp), vec3_sub(want, cp));
        let r_new = mat3_mul(&r_swing, &g[clav].0);
        let r_loc = if let Some(p) = parents[clav] {
            mat3_mul(&mat3_transpose(&g[p].0), &r_new)
        } else {
            r_new
        };
        let mut q_new = mat3_to_quat(&r_loc);
        let ang = quat_angle_deg(q_init, q_new);
        if ang > max_deg && ang > 1e-3 {
            q_new = quat_slerp(q_init, q_new, (max_deg / ang).clamp(0.0, 1.0));
        }
        locals[clav].0 = local_to_stored_quat(q_new, clav, SkeletonConvention::LegacyUnreal);
        moved = true;
    }
    moved
}

fn is_weapon_hold_slot(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "idle_rifle"
            | "idle_biggun"
            | "rifle_aimed"
            | "biggun_aimed"
            | "rifle_burst"
            | "biggun_burst"
            | "crouch_aimed"
            | "crouch_burst"
    )
}

struct StockBaseline {
    height: f32,
    floor_z: f32,
    center_xy: [f32; 2],
    weapon_rotation: Mat3,
    weapon_offset: [f32; 3],
}

fn measure_stock_baseline(stock: &IrCharacter) -> Result<StockBaseline> {
    let bind_g = eval_world_bind_transforms(&stock.skeleton, SkeletonConvention::LegacyUnreal);
    let pose_g = idle_pose(stock);
    let pts = eval_lbs_mesh(&stock.mesh, &bind_g, &pose_g);
    let fz = measure_floor_z(&pts);
    let (_, hi) = mesh_bounds(&pts);
    let h = (hi[2] - fz).max(1.0);

    let collapse = build_collapse_map(&stock.skeleton, &stock.skeleton);
    let center_xy =
        landmark_midline_xy(&collapse.src_rig, &bind_g, &MAT3_IDENTITY).unwrap_or_else(|| {
            let bind_pts = eval_lbs_mesh(&stock.mesh, &bind_g, &bind_g);
            let (blo, bhi) = mesh_bounds(&bind_pts);
            [0.5 * (blo[0] + bhi[0]), 0.5 * (blo[1] + bhi[1])]
        });
    let stock_hand_idx = collapse
        .src_rig
        .landmarks
        .get(&CanonicalBone::RightHand)
        .copied()
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: format!(
                "{}: target stock skeleton has no RightHand bone",
                stock.name
            ),
        })?;
    // Preserve roll as well as aim. With no weapon socket the hand is
    // the only available reference frame.
    let weapon = find_weapon_bone_idx(&stock.mesh).unwrap_or(stock_hand_idx);
    let weapon_rotation = pose_g[weapon].0;

    Ok(StockBaseline {
        height: h,
        floor_z: fz,
        center_xy,
        weapon_rotation,
        weapon_offset: vec3_sub(pose_g[weapon].1, pose_g[stock_hand_idx].1),
    })
}

fn select_stock_animations(stock: &IrCharacter, slots: &[String]) -> Result<Vec<IrAnimSequence>> {
    if slots.is_empty() {
        return Ok(stock.animations.clone());
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for slot in slots {
        let key = slot.trim().to_ascii_lowercase();
        if !seen.insert(key.clone()) {
            continue;
        }
        if let Some(seq) = stock
            .animations
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(slot.trim()))
        {
            out.push(seq.clone());
        }
    }
    if out.is_empty() {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!(
                "{}: none of requested stock slots {:?} found",
                stock.name, slots
            ),
        });
    }
    Ok(out)
}

/// Bake non-unit [`IrBone::bind_scale`] down the skeleton hierarchy and bake
/// [`IrSkeletalMesh::legacy_placement`] (`RotOrigin * (MeshScale * (v - MeshOrigin))`)
/// directly into `ch`'s vertices, normals, skeleton, animations, and sockets so
/// mesh space equals UT2004 pawn space (`legacy_placement == None`, `bind_scale == [1,1,1]`).
pub fn normalize_to_pawn_space(ch: &IrCharacter) -> IrCharacter {
    let mut out = ch.clone();
    bake_non_unit_bind_scales(&mut out);
    bake_pawn_placement(&mut out);
    out
}

pub(crate) fn bake_pawn_placement(out: &mut IrCharacter) {
    // Turned placeholder normals would look like real ones.
    out.mesh.ensure_smooth_normals();
    let Some(p) = out.mesh.legacy_placement.take() else {
        out.sync_mesh_skeleton();
        return;
    };

    let [sx, sy, sz] = p.scale_axes();
    let q_place = rotator_quat(p.rotation);
    let r_place = quat_to_mat3(q_place);
    let place = |point| mat3_mul_vec(&r_place, p.scaled_offset(point));
    for v in &mut out.mesh.vertices {
        v.position = place(v.position);
        let n_scaled = [v.normal[0] / sx, v.normal[1] / sy, v.normal[2] / sz];
        v.normal = normalize3(mat3_mul_vec(&r_place, n_scaled)).unwrap_or([0.0, 0.0, 1.0]);
    }
    for morph in &mut out.mesh.morph_targets {
        for d in &mut morph.position_deltas {
            *d = mat3_mul_vec(&r_place, [d[0] * sx, d[1] * sy, d[2] * sz]);
        }
    }
    if sx * sy * sz < 0.0 {
        for tri in out.mesh.indices.as_chunks_mut::<3>().0 {
            tri.swap(1, 2);
        }
    }

    let conv = SkeletonConvention::Standard;
    // A child offset is expressed in its parent's frame. Apply MeshScale in
    // mesh space and bring the offset back into that frame.
    let bind = p
        .nonuniform()
        .then(|| eval_world_bind_transforms(&out.skeleton, conv));
    let local_offset = |parent: usize, t: [f32; 3]| {
        let Some(bind) = &bind else {
            return vec3_scale(t, (sx.abs() + sy.abs() + sz.abs()) / 3.0);
        };
        let r = bind.get(parent).map_or(MAT3_IDENTITY, |b| b.0);
        let [x, y, z] = mat3_mul_vec(&r, t);
        mat3_mul_vec(&mat3_transpose(&r), [x * sx, y * sy, z * sz])
    };
    for (b, bone) in out.skeleton.bones.iter_mut().enumerate() {
        if bone.parent < 0 {
            bone.bind_translation = place(bone.bind_translation);
            let q_loc = stored_to_local_quat(bone.bind_rotation, b, conv);
            let q_new = quat_normalize(quat_mul(q_place, q_loc));
            bone.bind_rotation = local_to_stored_quat(q_new, b, conv);
        } else {
            bone.bind_translation = local_offset(bone.parent as usize, bone.bind_translation);
        }
    }

    for seq in &mut out.animations {
        for tr in &mut seq.tracks {
            let b = tr.bone;
            let Some(parent) = out.skeleton.bones.get(b).map(|bone| bone.parent) else {
                continue;
            };
            if parent < 0 {
                for t in &mut tr.translations {
                    *t = place(*t);
                }
                for q in &mut tr.rotations {
                    let q_loc = stored_to_local_quat(*q, b, conv);
                    let q_new = quat_normalize(quat_mul(q_place, q_loc));
                    *q = local_to_stored_quat(q_new, b, conv);
                }
            } else {
                for t in &mut tr.translations {
                    *t = local_offset(parent as usize, *t);
                }
            }
        }
    }

    for sock in &mut out.mesh.sockets {
        sock.translation = local_offset(sock.bone as usize, sock.translation);
    }

    out.sync_mesh_skeleton();
}

/// Propagate non-unit bone `bind_scale` factors (common in UE5 rigs like
/// `Lilith_Body` `bind_scale = [2, 2, 2]`) into child translations and animation
/// translation tracks so quaternion-translation FK matches `vertices`.
fn bake_non_unit_bind_scales(ch: &mut IrCharacter) {
    let n = ch.skeleton.bones.len();
    if n == 0 {
        return;
    }
    let has_non_unit = ch.skeleton.bones.iter().any(|b| {
        b.bind_scale
            .iter()
            .any(|&s| s.is_finite() && (s - 1.0).abs() > 1e-4)
    });
    if !has_non_unit {
        return;
    }

    let (order, safe_parents) =
        crate::convert::precision_retarget::convention::safe_topo_order(&ch.skeleton);
    let mut cum_scale = vec![[1.0f32; 3]; n];
    let mut parent_scale = vec![[1.0f32; 3]; n];
    for &i in &order {
        let ps = safe_parents[i].map_or([1.0, 1.0, 1.0], |p| cum_scale[p]);
        parent_scale[i] = ps;
        let ls = ch.skeleton.bones[i].bind_scale;
        let all_pos_finite = ls.iter().all(|&s| s.is_finite() && s > 1e-6);
        let tol = 1e-3 * ls[0].abs().max(1.0);
        let is_uniform = (ls[0] - ls[1]).abs() <= tol && (ls[1] - ls[2]).abs() <= tol;

        let bt = ch.skeleton.bones[i].bind_translation;
        ch.skeleton.bones[i].bind_translation = [bt[0] * ps[0], bt[1] * ps[1], bt[2] * ps[2]];

        if !all_pos_finite || !is_uniform {
            tracing::warn!(
                bone = %ch.skeleton.bones[i].name,
                bind_scale = ?ls,
                "skipping non-uniform or non-positive bind_scale during normalization"
            );
            cum_scale[i] = ps;
        } else {
            cum_scale[i] = [ps[0] * ls[0], ps[1] * ls[1], ps[2] * ls[2]];
            ch.skeleton.bones[i].bind_scale = [1.0, 1.0, 1.0];
        }
    }

    for seq in &mut ch.animations {
        for tr in &mut seq.tracks {
            if let Some(&ps) = parent_scale.get(tr.bone) {
                for t in &mut tr.translations {
                    *t = [t[0] * ps[0], t[1] * ps[1], t[2] * ps[2]];
                }
            }
        }
    }
    ch.sync_mesh_skeleton();
}

/// Smoothly distribute endpoint quaternion/translation loop error so looping
/// UT2004 clips satisfy zero seam discrepancy between first and last keys.
fn close_sequence_loops(seq: &mut IrAnimSequence) {
    if seq.num_frames < 2 {
        return;
    }
    for tr in &mut seq.tracks {
        // The shared closer handles translations only on the rotation key grid.
        let n = tr.translations.len();
        if n >= 2 && n != tr.rotations.len() {
            let delta = vec3_sub(tr.translations[0], tr.translations[n - 1]);
            for (f, t) in tr.translations.iter_mut().enumerate() {
                let u = f as f32 / (n - 1) as f32;
                *t = vec3_add(*t, vec3_scale(delta, u * u));
            }
            tr.translations[n - 1] = tr.translations[0];
        }
        crate::convert::precision_retarget::motion_fit::close_loop_track(
            &mut tr.rotations,
            &mut tr.translations,
        );
        enforce_quat_continuity(&mut tr.rotations);
    }
}

/// Align `src` (in `LegacyUnreal` convention with `legacy_placement = None`)
/// to match `stock` standing height, horizontal facing yaw, XY center, and floor Z.
fn align_source_character_to_stock(
    src: &mut IrCharacter,
    stock: &IrCharacter,
    stock_height: f32,
    stock_floor_z: f32,
    stock_center_xy: [f32; 2],
) -> f32 {
    let src_bind = eval_world_bind_transforms(&src.skeleton, SkeletonConvention::LegacyUnreal);
    let stock_bind = eval_world_bind_transforms(&stock.skeleton, SkeletonConvention::LegacyUnreal);
    let collapse = build_collapse_map(&src.skeleton, &stock.skeleton);

    // 1. Horizontal facing yaw from Left -> Right landmark vectors.
    let yaw_rad = estimate_horizontal_yaw_delta(&src_bind, &stock_bind, &collapse);
    let (sy, cy) = (yaw_rad as f64).sin_cos();
    let r_yaw: Mat3 = [
        [cy as f32, -sy as f32, 0.0],
        [sy as f32, cy as f32, 0.0],
        [0.0, 0.0, 1.0],
    ];
    let q_yaw = mat3_to_quat(&r_yaw);

    // 2. Measure height, floor Z, and XY center after yaw rotation (using bind pose or Idle_Rifle/Rest).
    let src_idle = find_anim_ci(&src.animations, "Idle_Rifle")
        .or_else(|| find_anim_ci(&src.animations, "Idle_Rest"));
    let src_pose = match src_idle {
        Some(seq) => {
            eval_world_frame_transforms(&src.skeleton, seq, 0, SkeletonConvention::LegacyUnreal)
        }
        None => src_bind.clone(),
    };
    let posed_pts = eval_lbs_mesh(&src.mesh, &src_bind, &src_pose);
    let rot_pts: Vec<[f32; 3]> = posed_pts.iter().map(|&p| mat3_mul_vec(&r_yaw, p)).collect();
    let (_, rhi) = mesh_bounds(&rot_pts);
    let r_floor = measure_floor_z(&rot_pts);
    let r_h = (rhi[2] - r_floor).max(1e-3);
    let scale = (stock_height / r_h).clamp(0.01, 100.0);

    let (r_cx, r_cy) = landmark_midline_xy(&collapse.src_rig, &src_bind, &r_yaw)
        .map(|c| (c[0], c[1]))
        .unwrap_or_else(|| {
            let bind_rot: Vec<[f32; 3]> = src
                .mesh
                .vertices
                .iter()
                .map(|v| mat3_mul_vec(&r_yaw, v.position))
                .collect();
            let (blo, bhi) = mesh_bounds(&bind_rot);
            (0.5 * (blo[0] + bhi[0]), 0.5 * (blo[1] + bhi[1]))
        });
    let trans = [
        stock_center_xy[0] - scale * r_cx,
        stock_center_xy[1] - scale * r_cy,
        stock_floor_z - scale * r_floor,
    ];

    apply_similarity_to_character(src, scale, &r_yaw, q_yaw, trans);
    scale
}

fn landmark_midline_xy(
    rig: &crate::mixer::rig::RigMap,
    bind: &[Transform3],
    rot: &Mat3,
) -> Option<[f32; 2]> {
    if let Some(&pi) = rig.landmarks.get(&CanonicalBone::Pelvis) {
        let p = mat3_mul_vec(rot, bind[pi].1);
        return Some([p[0], p[1]]);
    }
    let mut sx = 0.0f32;
    let mut sy = 0.0f32;
    let mut n = 0usize;
    for c in [CanonicalBone::Chest, CanonicalBone::Head] {
        if let Some(&i) = rig.landmarks.get(&c) {
            let p = mat3_mul_vec(rot, bind[i].1);
            sx += p[0];
            sy += p[1];
            n += 1;
        }
    }
    (n > 0).then_some([sx / n as f32, sy / n as f32])
}

fn estimate_horizontal_yaw_delta(
    src_bind: &[Transform3],
    stock_bind: &[Transform3],
    collapse: &crate::convert::precision_retarget::BoneCollapseMap,
) -> f32 {
    let lr_vec = |rig: &crate::mixer::rig::RigMap, xf: &[Transform3]| -> Option<[f32; 2]> {
        let mut sx = 0.0f32;
        let mut sy = 0.0f32;
        let mut count = 0usize;
        for (l, r) in [
            (CanonicalBone::LeftUpperArm, CanonicalBone::RightUpperArm),
            (CanonicalBone::LeftForearm, CanonicalBone::RightForearm),
            (CanonicalBone::LeftClavicle, CanonicalBone::RightClavicle),
            (CanonicalBone::LeftThigh, CanonicalBone::RightThigh),
            (CanonicalBone::LeftCalf, CanonicalBone::RightCalf),
            (CanonicalBone::LeftFoot, CanonicalBone::RightFoot),
        ] {
            let (Some(&li), Some(&ri)) = (rig.landmarks.get(&l), rig.landmarks.get(&r)) else {
                continue;
            };
            let lp = xf[li].1;
            let rp = xf[ri].1;
            let dx = rp[0] - lp[0];
            let dy = rp[1] - lp[1];
            let hl = dx.hypot(dy);
            if hl > 1e-3 {
                sx += dx / hl;
                sy += dy / hl;
                count += 1;
            }
        }
        (count > 0 && sx * sx + sy * sy > 1e-4).then_some([sx, sy])
    };

    let (Some(vs), Some(vt)) = (
        lr_vec(&collapse.src_rig, src_bind),
        lr_vec(&collapse.dst_rig, stock_bind),
    ) else {
        return 0.0;
    };
    let ang_s = vs[1].atan2(vs[0]);
    let ang_t = vt[1].atan2(vt[0]);
    let mut delta = ang_t - ang_s;
    while delta > std::f32::consts::PI {
        delta -= std::f32::consts::TAU;
    }
    while delta <= -std::f32::consts::PI {
        delta += std::f32::consts::TAU;
    }
    // Snap cleanly when within 12 deg of an axis multiple (90 deg).
    let q = (delta / std::f32::consts::FRAC_PI_2).round();
    let snapped = q * std::f32::consts::FRAC_PI_2;
    if (delta - snapped).abs() < 12.0f32.to_radians() {
        snapped
    } else {
        delta
    }
}

fn apply_similarity_to_character(
    ch: &mut IrCharacter,
    scale: f32,
    r_mat: &Mat3,
    q_rot: [f32; 4],
    trans: [f32; 3],
) {
    let xf_pt = |p: [f32; 3]| -> [f32; 3] {
        let rp = mat3_mul_vec(r_mat, p);
        [
            rp[0] * scale + trans[0],
            rp[1] * scale + trans[1],
            rp[2] * scale + trans[2],
        ]
    };

    for v in &mut ch.mesh.vertices {
        v.position = xf_pt(v.position);
        v.normal = normalize3(mat3_mul_vec(r_mat, v.normal)).unwrap_or([0.0, 0.0, 1.0]);
    }
    for morph in &mut ch.mesh.morph_targets {
        for d in &mut morph.position_deltas {
            *d = vec3_scale(mat3_mul_vec(r_mat, *d), scale);
        }
    }
    if mat3_det(r_mat) < 0.0 {
        for tri in ch.mesh.indices.as_chunks_mut::<3>().0 {
            tri.swap(1, 2);
        }
    }

    let root_flags: Vec<bool> = ch.skeleton.bones.iter().map(|b| b.parent < 0).collect();
    for (b, bone) in ch.skeleton.bones.iter_mut().enumerate() {
        if root_flags[b] {
            bone.bind_translation = xf_pt(bone.bind_translation);
            let q_loc =
                stored_to_local_quat(bone.bind_rotation, b, SkeletonConvention::LegacyUnreal);
            let q_new = quat_normalize(quat_mul(q_rot, q_loc));
            bone.bind_rotation = local_to_stored_quat(q_new, b, SkeletonConvention::LegacyUnreal);
        } else {
            bone.bind_translation = [
                bone.bind_translation[0] * scale,
                bone.bind_translation[1] * scale,
                bone.bind_translation[2] * scale,
            ];
        }
    }

    for seq in &mut ch.animations {
        for tr in &mut seq.tracks {
            let b = tr.bone;
            if root_flags.get(b).copied().unwrap_or(false) {
                for t in &mut tr.translations {
                    *t = xf_pt(*t);
                }
                for q in &mut tr.rotations {
                    let q_loc = stored_to_local_quat(*q, b, SkeletonConvention::LegacyUnreal);
                    let q_new = quat_normalize(quat_mul(q_rot, q_loc));
                    *q = local_to_stored_quat(q_new, b, SkeletonConvention::LegacyUnreal);
                }
            } else {
                for t in &mut tr.translations {
                    *t = [t[0] * scale, t[1] * scale, t[2] * scale];
                }
            }
        }
    }

    for sock in &mut ch.mesh.sockets {
        sock.translation = [
            sock.translation[0] * scale,
            sock.translation[1] * scale,
            sock.translation[2] * scale,
        ];
    }

    ch.sync_mesh_skeleton();
}

fn ground_sequence_to_floor(mesh: &IrSkeletalMesh, seq: &mut IrAnimSequence, target_floor_z: f32) {
    if mesh.vertices.is_empty() || mesh.skeleton.bones.is_empty() {
        return;
    }
    let bind_g = eval_world_bind_transforms(&mesh.skeleton, SkeletonConvention::LegacyUnreal);
    let n_frames = seq.num_frames.max(1) as usize;
    let mut min_z = f32::INFINITY;
    for f in 0..n_frames {
        let pose_g =
            eval_world_frame_transforms(&mesh.skeleton, seq, f, SkeletonConvention::LegacyUnreal);
        let pts = eval_lbs_mesh(mesh, &bind_g, &pose_g);
        min_z = min_z.min(measure_floor_z(&pts));
    }
    if !min_z.is_finite() {
        return;
    }
    let dz = target_floor_z - min_z;
    if dz.abs() <= 1e-4 {
        return;
    }

    let mut root_indices: Vec<usize> = mesh
        .skeleton
        .bones
        .iter()
        .enumerate()
        .filter_map(|(i, b)| (b.parent < 0).then_some(i))
        .collect();
    if root_indices.is_empty() && !mesh.skeleton.bones.is_empty() {
        root_indices.push(0);
    }
    let rate = if seq.rate.is_finite() && seq.rate > 1e-3 {
        seq.rate
    } else {
        30.0
    };
    for root in root_indices {
        if let Some(tr) = seq.tracks.iter_mut().find(|t| t.bone == root) {
            let key_count = tr.times.len().max(tr.rotations.len()).max(n_frames);
            if tr.times.is_empty() {
                tr.times = (0..key_count).map(|f| f as f32 / rate).collect();
            }
            if tr.translations.is_empty() {
                let mut base = mesh.skeleton.bones[root].bind_translation;
                base[2] += dz;
                tr.translations = vec![base; key_count];
            } else {
                for t in &mut tr.translations {
                    t[2] += dz;
                }
            }
        } else {
            let mut base = mesh.skeleton.bones[root].bind_translation;
            base[2] += dz;
            seq.tracks.push(IrBoneTrack {
                bone: root,
                times: (0..n_frames).map(|f| f as f32 / rate).collect(),
                rotations: vec![mesh.skeleton.bones[root].bind_rotation; n_frames],
                translations: vec![base; n_frames],
                scales: Vec::new(),
            });
        }
    }
}

fn idle_pose(ch: &IrCharacter) -> Vec<Transform3> {
    let conv = SkeletonConvention::LegacyUnreal;
    match find_anim_ci(&ch.animations, "Idle_Rifle")
        .or_else(|| find_anim_ci(&ch.animations, "Idle_Rest"))
        .or_else(|| ch.animations.first())
    {
        Some(seq) => eval_world_frame_transforms(&ch.skeleton, seq, 0, conv),
        None => eval_world_bind_transforms(&ch.skeleton, conv),
    }
}

fn ensure_weapon_grip_bone(
    ch: &mut IrCharacter,
    stock_weapon_rotation: Mat3,
    stock_offset: [f32; 3],
) -> bool {
    let collapse = build_collapse_map(&ch.skeleton, &ch.skeleton);
    let Some(&hand_bone) = collapse.src_rig.landmarks.get(&CanonicalBone::RightHand) else {
        return false;
    };

    // R_hand * R_local must reproduce the complete stock socket frame.
    let hand_inverse = mat3_transpose(&idle_pose(ch)[hand_bone].0);
    let r_local = mat3_mul(&hand_inverse, &stock_weapon_rotation);
    let t_local = mat3_mul_vec(&hand_inverse, stock_offset);

    let is_reparentable_leaf = |ch_ref: &IrCharacter, idx: usize| -> bool {
        if idx <= hand_bone {
            return false;
        }
        let has_children = ch_ref.skeleton.bones.iter().any(|b| b.parent == idx as i32);
        let has_weights = ch_ref.mesh.vertices.iter().any(|v| {
            v.influences
                .iter()
                .any(|i| i.bone as usize == idx && i.weight > 1e-4)
        });
        !has_children && !has_weights
    };

    let update_bone_in_place = |ch_mut: &mut IrCharacter, wb: usize| {
        ch_mut.skeleton.bones[wb].parent = hand_bone as i32;
        ch_mut.skeleton.bones[wb].bind_translation = t_local;
        ch_mut.skeleton.bones[wb].bind_rotation =
            local_to_stored_quat(mat3_to_quat(&r_local), wb, SkeletonConvention::LegacyUnreal);
        for seq in &mut ch_mut.animations {
            seq.tracks.retain(|tr| tr.bone != wb);
        }
    };

    // Match `WEAPON_NAMES` (`verify.rs`) and `find_weapon_bone` (`gate.rs`): prefer
    // updating `ut_righthand` first, then an updateable `Bone_weapon` leaf, or append
    // `ut_righthand` under `hand_bone`. Never duplicate `ut_righthand`, and never
    // reparent an earlier-index weapon bone to a later-index `hand_bone`.
    let existing_ut_rh = ch
        .skeleton
        .bones
        .iter()
        .position(|b| b.name.eq_ignore_ascii_case("ut_righthand"));
    let existing_bone_weapon = ch
        .skeleton
        .bones
        .iter()
        .position(|b| b.name.eq_ignore_ascii_case("Bone_weapon"));
    let wb_idx = if let Some(urh) = existing_ut_rh {
        if is_reparentable_leaf(ch, urh) {
            update_bone_in_place(ch, urh);
            urh
        } else {
            return false;
        }
    } else if let Some(wb) = existing_bone_weapon.filter(|&i| is_reparentable_leaf(ch, i)) {
        update_bone_in_place(ch, wb);
        wb
    } else {
        let wb = ch.skeleton.bones.len();
        let mut bone = IrBone::new("ut_righthand", hand_bone as i32);
        bone.bind_translation = t_local;
        bone.bind_rotation =
            local_to_stored_quat(mat3_to_quat(&r_local), wb, SkeletonConvention::LegacyUnreal);
        ch.skeleton.add_bone(bone);
        wb
    };

    // Align reparentable leaf siblings (`Bone_weapon`, `b_RightWeapon`) too so any lookup
    // agrees with the primary weapon socket.
    for sibling in ["Bone_weapon", "b_RightWeapon"] {
        if let Some(sib) = ch
            .skeleton
            .bones
            .iter()
            .position(|b| b.name.eq_ignore_ascii_case(sibling))
        {
            if sib != wb_idx && is_reparentable_leaf(ch, sib) {
                update_bone_in_place(ch, sib);
            }
        }
    }

    ch.sync_mesh_skeleton();
    true
}

fn find_weapon_bone_idx(mesh: &IrSkeletalMesh) -> Option<usize> {
    const CANDIDATES: &[&str] = &[
        "ut_righthand",
        "Bone_weapon",
        "b_RightWeapon",
        "weaponbone",
        "weapon",
    ];
    for &cand in CANDIDATES {
        if let Some(i) = mesh
            .skeleton
            .bones
            .iter()
            .position(|b| b.name.eq_ignore_ascii_case(cand))
        {
            return Some(i);
        }
    }
    None
}

fn find_anim_ci<'a>(anims: &'a [IrAnimSequence], name: &str) -> Option<&'a IrAnimSequence> {
    anims.iter().find(|a| a.name.eq_ignore_ascii_case(name))
}

fn is_loop_slot(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "idle_rest"
            | "idle_rifle"
            | "idle_biggun"
            | "idle_character01"
            | "idle_character02"
            | "idle_character03"
            | "idle_chat"
            | "crouch"
            | "crouchf"
            | "crouchb"
            | "crouchl"
            | "crouchr"
            | "swim_tread"
            | "turnl"
            | "turnr"
            | "crouch_turnl"
            | "crouch_turnr"
            | "vehicle_driving"
    ) || lower.starts_with("run")
        || lower.starts_with("walk")
        || lower.starts_with("idle")
        || lower.starts_with("loop")
        || lower.starts_with("swim")
}

fn is_grounded_slot(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "idle_rest"
            | "idle_rifle"
            | "idle_biggun"
            | "idle_character01"
            | "idle_character02"
            | "idle_character03"
    ) || super::verify::GROUNDED_MOVES
        .iter()
        .any(|slot| slot.eq_ignore_ascii_case(&lower))
}

fn mesh_bounds(pts: &[[f32; 3]]) -> ([f32; 3], [f32; 3]) {
    if pts.is_empty() {
        return ([0.0; 3], [0.0; 3]);
    }
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for p in pts {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    (lo, hi)
}

fn normalize3(v: [f32; 3]) -> Option<[f32; 3]> {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    (l.is_finite() && l > 1e-6).then_some([v[0] / l, v[1] / l, v[2] / l])
}

fn collect_search_dirs(path: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(parent) = path.parent() {
        dirs.push(parent.to_path_buf());
        if let Some(grand) = parent.parent() {
            for sub in ["Textures", "System"] {
                let d = grand.join(sub);
                if d.is_dir() {
                    dirs.push(d);
                }
            }
        }
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{IrInfluence, IrVertex};

    // Add one import and an inline export body to the shared UE3 fixture.
    fn ue3_extra(class: &str, object: &str, names: &[&str], body: &[i32]) -> Vec<u8> {
        let bytes = crate::package::fixtures::minimal_ue3_package(512, class, object);
        let hdr = Package::parse(&bytes).unwrap().header;
        let names_at = hdr.name_offset as usize;
        let export_at = hdr.export_offset as usize;
        let mut w = crate::binary::BinaryWriter::new();
        w.write_bytes(&bytes[..names_at]);
        w.write_bytes(&bytes[hdr.import_offset as usize..names_at - 8]);
        w.write_i32(5); // object name of import -2
        w.write_i32(0);
        // The fixture header stores name, export and import count/offset pairs from byte 25.
        w.patch_bytes(41, &2_i32.to_le_bytes());
        w.patch_bytes(25, &(5 + names.len() as i32).to_le_bytes());
        w.patch_bytes(29, &(w.position() as i32).to_le_bytes());
        w.write_bytes(&bytes[names_at..export_at]);
        for name in names {
            crate::package::primitives::write_fstring_fixed(&mut w, name);
            w.write_u64(0);
        }
        let export = w.position();
        w.patch_bytes(37, &(export as i32).to_le_bytes());
        w.write_bytes(&bytes[export_at..]);
        w.patch_bytes(export + 32, &(4 * body.len() as i32).to_le_bytes());
        w.patch_bytes(export + 36, &(w.position() as i32).to_le_bytes());
        for &v in body {
            w.write_i32(v);
        }
        w.into_bytes()
    }

    fn resolve_extra_texture(class: &str, separate_texture: bool) {
        let dir = std::env::temp_dir().join(format!(
            "precision-extra-{separate_texture}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mat = dir.join("material.upk");
        let tex = dir.join("texture.upk");
        let material = ue3_extra(
            class,
            "M",
            &[
                "T_D",
                "TextureParameterValues",
                "ArrayProperty",
                "ParameterValue",
                "ObjectProperty",
            ],
            &[0, 6, 0, 7, 0, 40, 0, 1, 8, 0, 9, 0, 4, 0, -2, 0, 0, 0, 0],
        );
        let texture = ue3_extra(
            "Texture2D",
            "T_D",
            &["M", "Format", "ByteProperty", "PF_DXT5"],
            &[
                0, 6, 0, 7, 0, 8, 0, 8, 0, 0, 0, 0, 0, 0, 0, 1, 0, 16, 16, -1, 0, 0, 0, 0, 4, 4,
            ],
        );
        std::fs::write(&mat, material).unwrap();
        std::fs::write(&tex, &texture).unwrap();
        let data = if separate_texture {
            ue3_extra("SkeletalMesh", "Hero", &["M"], &[])
        } else {
            texture
        };
        let pkg = Package::parse(&data).unwrap();
        let mut paths = vec![mat];
        if separate_texture {
            paths.push(tex);
        }
        for _ in 0..paths.len() {
            let mut closure = CharacterClosure::new(
                CharacterSource::ActorXPsk {
                    path: "Hero.psk".into(),
                },
                IrCharacter::new("Hero"),
            );
            closure
                .character
                .mesh
                .materials
                .push(crate::ir::IrMeshMaterial {
                    texture_ref: -2,
                    ..Default::default()
                });
            closure.textures.push(None);
            augment_ue3_closure_from_extras(&mut closure, &pkg, &data, &paths);
            assert_eq!(closure.textures[0].as_ref().unwrap().name, "T_D");
            paths.reverse();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn extra_material_class_is_case_insensitive() {
        resolve_extra_texture("materialinstancetimevarying", false);
        resolve_extra_texture("mAtErialInstanceTimeVarying", false);
    }

    #[test]
    fn extra_material_finds_separate_texture_in_either_order() {
        resolve_extra_texture("MaterialInstanceTimeVarying", true);
    }

    fn root_clip(name: &str, z: &[f32]) -> IrAnimSequence {
        let mut seq = IrAnimSequence::new(name);
        seq.num_frames = z.len() as i32;
        let mut track = IrBoneTrack::new(0);
        track.times = (0..z.len()).map(|f| f as f32 / seq.rate).collect();
        track.translations = z.iter().map(|&v| [0., 0., v]).collect();
        track.rotations = vec![QUAT_IDENTITY; z.len()];
        seq.tracks.push(track);
        seq
    }

    fn standing_character() -> IrCharacter {
        let mut ch = IrCharacter::new("Hero");
        ch.skeleton.add_bone(IrBone::new("Bip01 Pelvis", -1));
        let mut hand = IrBone::new("Bip01 R Hand", 0);
        hand.bind_translation = [10., -10., 15.];
        ch.skeleton.add_bone(hand);
        for p in [[0., 0., -44.], [10., 0., 48.], [0., 10., 48.]] {
            let mut v = IrVertex::new(p, [0.; 2]);
            v.influences.push(IrInfluence {
                bone: 0,
                weight: 1.,
            });
            ch.mesh.add_vertex(v);
        }
        ch.mesh.indices = vec![0, 1, 2];
        ch.mesh.sections.push(crate::ir::IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        });
        ch.mesh.materials.push(crate::ir::IrMeshMaterial::default());
        ch.animations.push(root_clip("Idle_Rifle", &[0., 0.]));
        ch.sync_mesh_skeleton();
        ch
    }

    fn port_clone(ch: &IrCharacter, mode: PrecisionPortMode) -> Result<PrecisionPortOutput> {
        port_character_precision(
            ch,
            PrecisionSourceEngine::Ue5,
            ch,
            &PrecisionPortConfig {
                mode,
                ..Default::default()
            },
        )
    }

    #[test]
    fn loose_part_keeps_its_bone_turns() {
        use std::f32::consts::FRAC_1_SQRT_2 as H;
        let mut ch = standing_character();
        ch.skeleton.bones[1].bind_rotation = [0., 0., H, H];
        let mut finger = IrBone::new("Bip01 R Finger0", 1);
        finger.bind_translation = [10., 0., 0.];
        ch.skeleton.add_bone(finger);
        // A plate that hangs where the bone would be if its parent turned
        // the other way.
        let mut v = IrVertex::new([10., -20., 15.], [0.; 2]);
        v.influences.push(IrInfluence {
            bone: 2,
            weight: 1.,
        });
        ch.mesh.add_vertex(v);
        ch.sync_mesh_skeleton();
        for mode in [
            PrecisionPortMode::RebindToTarget,
            PrecisionPortMode::PreserveSourceRig,
        ] {
            let out = port_clone(&ch, mode).unwrap().character;
            let q = out.skeleton.bones[1].bind_rotation;
            assert!((q[2] * q[3] - 0.5).abs() < 1e-3, "{mode:?}: {q:?}");
            let p = out.mesh.vertices[3].position;
            let near = [10., -20., 15.]
                .iter()
                .zip(p)
                .all(|(a, b)| (a - b).abs() < 0.1);
            assert!(near, "{mode:?}: {p:?}");
        }
    }

    #[test]
    fn precision_glb_uses_stock_units() {
        for (mode, units) in [
            (PrecisionPortMode::RebindToTarget, 0.01),
            (PrecisionPortMode::PreserveSourceRig, 0.02),
        ] {
            let mut ch = standing_character();
            ch.mesh.meters_per_uu = units;
            let out = port_clone(&ch, mode).unwrap();
            let glb = crate::export::gltf::export_character_glb(&out.character).unwrap();
            let n = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
            let doc: serde_json::Value = serde_json::from_slice(&glb[20..20 + n]).unwrap();
            let i = doc["meshes"][0]["primitives"][0]["attributes"]["POSITION"]
                .as_u64()
                .unwrap();
            let pos = &doc["accessors"][i as usize];
            let h = pos["max"][1].as_f64().unwrap() - pos["min"][1].as_f64().unwrap();
            assert!((h - 1.7526).abs() < 1e-4, "{mode:?} height {h}");
        }
    }

    #[test]
    fn glb_refuses_source_alias() {
        let ch = standing_character();
        let dir = std::env::temp_dir().join(format!("precision-alias-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("Hero.ukx");
        let alias = dir.join("Hero.glb");
        std::fs::write(&source, b"original package").unwrap();
        std::fs::hard_link(&source, &alias).unwrap();
        let cfg = PrecisionPortConfig {
            export_glb_path: Some(alias),
            mode: PrecisionPortMode::RebindToTarget,
            ..Default::default()
        };
        let result = port_character_precision(&ch, PrecisionSourceEngine::Ue5, &ch, &cfg);
        assert_eq!(std::fs::read(&source).unwrap(), b"original package");
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("refusing to overwrite"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unsolved_socket_fails_gate() {
        let mut ch = standing_character();
        ch.skeleton.bones.insert(1, IrBone::new("ut_righthand", 0));
        ch.sync_mesh_skeleton();
        let out = port_clone(&ch, PrecisionPortMode::PreserveSourceRig).unwrap();
        assert!(!out.weapon_grip_solved && !out.report.passed);
        assert!(out.report.barrel_dot.is_none());
        assert!(out
            .report
            .notes
            .iter()
            .any(|n| n.contains("could not be solved")));
    }

    #[test]
    fn head_alias_ignores_weighted_accessory() {
        let mut ch = standing_character();
        ch.skeleton.add_bone(IrBone::new("Bip01 Head", 0));
        ch.skeleton.add_bone(IrBone::new("HeadGear", 2));
        ch.mesh.vertices[1].influences[0].bone = 3;
        ch.sync_mesh_skeleton();
        let path = PathBuf::from("Hero/Classes/Hero.uc");
        let mut files = HashMap::from([(
            path.clone(),
            b"class Hero;\n#exec MESH MODELIMPORT MESH=HeroMesh\n".to_vec(),
        )]);
        inject_precision_attach_names(&mut files, "Hero", &ch.mesh, false, &mut vec![]);
        let uc = String::from_utf8_lossy(&files[&path]);
        assert!(uc.contains(r#"BONE="Bip01 Head" TAG="head""#), "{uc}");
    }

    #[test]
    fn crouch_burst_preserves_recoil() {
        let mut ch = standing_character();
        ch.animations.push(root_clip("Crouch_Burst", &[0., 3., 8.]));
        ch.animations.push(root_clip("CrouchF", &[0., 3., 8.]));
        let out = port_clone(&ch, PrecisionPortMode::RebindToTarget).unwrap();
        let track = &out.character.animations[1].tracks[0];
        assert_eq!(track.translations[2][2] - track.translations[0][2], 8.);
        let crouch = &out.character.animations[2].tracks[0];
        assert_eq!(crouch.translations[0], crouch.translations[2]);
    }

    #[test]
    fn grip_keeps_driven_weapon_bone() {
        let mut ch = standing_character();
        ch.skeleton.add_bone(IrBone::new("Bone_weapon", 1));
        ch.skeleton.add_bone(IrBone::new("Muzzle", 2));
        ch.mesh.vertices[1].influences[0].bone = 2;
        let mut track = IrBoneTrack::new(2);
        track.times = vec![0., 1. / 30.];
        track.translations = vec![[0.; 3], [3., 0., 0.]];
        ch.animations[0].tracks.push(track.clone());
        ch.sync_mesh_skeleton();
        let muzzle =
            |ch: &IrCharacter| Rig::new(&ch.mesh).globals_at(Some(&ch.animations[0]), 1.)[3].t;
        let before = muzzle(&ch);
        assert!(ensure_weapon_grip_bone(&mut ch, MAT3_IDENTITY, [0.; 3]));
        assert_eq!(ch.skeleton.bones[4].name, "ut_righthand");
        assert_eq!(ch.animations[0].tracks[1].translations, track.translations);
        assert_eq!(muzzle(&ch), before);
    }

    fn check(ch: &IrCharacter, stock: &IrCharacter, name: &str) -> super::super::verify::CheckItem {
        verify_character_against_stock(
            "Hero",
            &Rig::new(&ch.mesh),
            &ch.animations,
            "Stock",
            &Rig::new(&stock.mesh),
            &stock.animations,
            &VerifyThresholds::default(),
        )
        .checks
        .into_iter()
        .find(|c| c.name == name)
        .unwrap()
    }

    #[test]
    fn grip_preserves_and_checks_palm_offset() {
        let mut stock = standing_character();
        let mut socket = IrBone::new("Bone_weapon", 1);
        socket.bind_translation = [15., 0., 0.];
        stock.skeleton.add_bone(socket);
        stock.sync_mesh_skeleton();
        let mut ch = stock.clone();
        ch.skeleton.bones[2].bind_translation = [0.; 3];
        ch.sync_mesh_skeleton();
        let bad = check(&ch, &stock, "weapons");
        assert_eq!(bad.status, super::super::verify::CheckStatus::Fail);
        assert!(bad.details["socket_delta_frac_height"].as_f64().unwrap() > 0.15);
        ch.skeleton.bones[1].bind_rotation = rotator_quat([0, 16384, 0]);
        ch.sync_mesh_skeleton();
        let cfg = PrecisionPortConfig {
            mode: PrecisionPortMode::PreserveSourceRig,
            ..Default::default()
        };
        let out = port_character_precision(&ch, PrecisionSourceEngine::Ue5, &stock, &cfg).unwrap();
        let solved = check(&out.character, &stock, "weapons");
        assert!(
            solved.details["socket_delta_frac_height"].as_f64().unwrap() < 1e-5,
            "{solved:?}"
        );
    }

    #[test]
    fn crouch_and_strafe_are_grounded_and_checked() {
        let stock = standing_character();
        for slot in ["CrouchF", "CrouchB", "CrouchL", "CrouchR", "WalkL", "WalkR"] {
            let mut ch = stock.clone();
            ch.animations.push(root_clip(slot, &[15., 15.]));
            assert_eq!(
                check(&ch, &stock, "ground").details["worst_move_delta_uu"],
                15.,
                "{slot}"
            );
            calibrate_idle_height_and_floor(&mut ch, 92., -44.);
            assert_eq!(
                check(&ch, &stock, "ground").details["worst_move_delta_uu"],
                0.,
                "{slot}"
            );
        }
    }

    #[test]
    fn grounding_finds_odd_frame_low_point() {
        let stock = standing_character();
        let mut ch = stock.clone();
        let mut z = [0.; 24];
        z[7] = -12.;
        ch.animations.push(root_clip("RunF", &z));
        assert_eq!(
            check(&ch, &stock, "ground").details["worst_move_delta_uu"],
            12.
        );
        calibrate_idle_height_and_floor(&mut ch, 92., -44.);
        assert_eq!(ch.animations[1].tracks[0].translations[7][2], 0.);
        assert_eq!(
            check(&ch, &stock, "ground").details["worst_move_delta_uu"],
            0.
        );
    }

    #[test]
    fn morph_deltas_follow_mesh_without_origin_shift() {
        let mut ch = standing_character();
        let delta = vec3_sub(ch.mesh.vertices[1].position, ch.mesh.vertices[0].position);
        ch.mesh.morph_targets.push(crate::ir::IrMorphTarget {
            name: "stretch".into(),
            position_deltas: vec![delta, [0.; 3], [0.; 3]],
        });
        ch.mesh.legacy_placement = Some(crate::ir::mesh::LegacyMeshPlacement {
            origin: [1., 2., 3.],
            rotation: [0, 16384, 0],
            scale: [2.; 3],
        });
        let mut ch = normalize_to_pawn_space(&ch);
        let matches = |ch: &IrCharacter| {
            let span = vec3_sub(ch.mesh.vertices[1].position, ch.mesh.vertices[0].position);
            assert!(vec3_dist(ch.mesh.morph_targets[0].position_deltas[0], span) < 1e-4);
        };
        matches(&ch);
        let q = rotator_quat([0, 16384, 0]);
        apply_similarity_to_character(&mut ch, 0.5, &quat_to_mat3(q), q, [3., 4., 5.]);
        matches(&ch);
    }

    #[test]
    fn nonuniform_placement_scales_child_offsets_in_mesh_axes() {
        let mut ch = standing_character();
        ch.skeleton.bones[0].bind_rotation = rotator_quat([0, 16384, 0]);
        ch.mesh.legacy_placement = Some(crate::ir::mesh::LegacyMeshPlacement {
            origin: [0.; 3],
            rotation: [0, -16384, 0],
            scale: [2., 1., 1.],
        });
        let mut seq = root_clip("Walk", &[1.]);
        seq.tracks[0].bone = 1;
        seq.tracks[0].translations = vec![[10., -10., 15.]];
        ch.animations = vec![seq];
        let out = normalize_to_pawn_space(&ch);
        // The parent's quarter turn puts local Y along the doubled mesh X axis.
        for t in [
            out.skeleton.bones[1].bind_translation,
            out.animations[0].tracks[0].translations[0],
        ] {
            assert!(vec3_dist(t, [10., -20., 15.]) < 1e-4, "{t:?}");
        }
    }

    #[test]
    fn placement_turns_real_normals_not_placeholders() {
        let mut ch = standing_character();
        assert!(crate::ir::mesh::has_placeholder_normals(&ch.mesh));
        ch.mesh.legacy_placement = Some(crate::ir::mesh::LegacyMeshPlacement {
            origin: [0.; 3],
            rotation: [0, 16384, -16384],
            scale: [2.; 3],
        });
        let mesh = normalize_to_pawn_space(&ch).mesh;
        let p = |i: usize| mesh.vertices[i].position;
        let face = vec3_cross(vec3_sub(p(2), p(0)), vec3_sub(p(1), p(0)));
        let face = vec3_normalize(face).unwrap();
        for v in &mesh.vertices {
            assert!(vec3_dist(v.normal, face) < 1e-4, "{:?} {face:?}", v.normal);
        }
    }

    #[test]
    fn precision_closes_translation_only_loop() {
        for count in [0, 1] {
            let mut seq = root_clip("RunF", &[0., 4., 12.]);
            seq.tracks[0].rotations.truncate(count);
            close_sequence_loops(&mut seq);
            let tr = &seq.tracks[0];
            assert_eq!(tr.translations[0], tr.translations[2]);
            assert_eq!(tr.rotations.len(), count);
        }
    }

    #[test]
    fn bake_non_unit_bind_scales_topo_and_skips_non_uniform_or_negative() {
        let mut ch = IrCharacter::new("scale_test");
        // Bone 0 is child of bone 1 (out-of-order topology!)
        let mut child = IrBone::new("child", 1);
        child.bind_translation = [1.0, 2.0, 3.0];
        let mut root = IrBone::new("root", -1);
        root.bind_scale = [2.0, 2.0, 2.0];
        let mut non_unif = IrBone::new("non_unif", 1);
        non_unif.bind_translation = [0.0, 1.0, 0.0];
        non_unif.bind_scale = [1.0, 2.0, 1.0];
        let mut neg = IrBone::new("neg", 1);
        neg.bind_scale = [-1.0, 1.0, 1.0];
        let mut neg_child = IrBone::new("neg_child", 3);
        neg_child.bind_translation = [0.0, 0.0, 4.0];

        ch.skeleton.add_bone(child);
        ch.skeleton.add_bone(root);
        ch.skeleton.add_bone(non_unif);
        ch.skeleton.add_bone(neg);
        ch.skeleton.add_bone(neg_child);

        ch.animations.push(IrAnimSequence {
            name: "Idle".into(),
            rate: 30.0,
            num_frames: 1,
            tracks: vec![IrBoneTrack {
                bone: 0,
                times: vec![0.0],
                rotations: vec![QUAT_IDENTITY],
                translations: vec![[1.0, 2.0, 3.0]],
                scales: Vec::new(),
            }],
            notifies: Vec::new(),
            curves: Vec::new(),
        });
        ch.sync_mesh_skeleton();

        let norm = normalize_to_pawn_space(&ch);
        assert_eq!(norm.skeleton.bones[0].bind_translation, [2.0, 4.0, 6.0]);
        assert_eq!(norm.skeleton.bones[1].bind_scale, [1.0, 1.0, 1.0]);
        assert_eq!(
            norm.animations[0].tracks[0].translations[0],
            [2.0, 4.0, 6.0]
        );
        // Non-uniform and negative scales were skipped safely (not propagated as negative/anisotropic).
        assert_eq!(norm.skeleton.bones[2].bind_scale, [1.0, 2.0, 1.0]);
        assert_eq!(norm.skeleton.bones[3].bind_scale, [-1.0, 1.0, 1.0]);
        // `neg_child` only received `root`'s uniform 2.0 scale, NOT `neg`'s `-1.0`.
        assert_eq!(norm.skeleton.bones[4].bind_translation, [0.0, 0.0, 8.0]);
    }

    #[test]
    fn ensure_weapon_grip_bone_preserves_topo_and_never_duplicates() {
        let mut ch = IrCharacter::new("weapon_topo");
        ch.skeleton.add_bone(IrBone::new("Bip01 Pelvis", -1));
        ch.skeleton.add_bone(IrBone::new("Bone_weapon", 0)); // index 1 < hand_bone 2!
        let mut hand = IrBone::new("Bip01 R Hand", 0);
        hand.bind_translation = [0.0, -10.0, 10.0];
        ch.skeleton.add_bone(hand);
        let mut v = IrVertex::new([0.0, -10.0, 10.0], [0.0, 0.0]);
        v.influences.push(IrInfluence {
            bone: 2,
            weight: 1.0,
        });
        ch.mesh.add_vertex(v);
        ch.sync_mesh_skeleton();

        let ok1 = ensure_weapon_grip_bone(&mut ch, MAT3_IDENTITY, [0.; 3]);
        assert!(ok1);
        assert_eq!(ch.skeleton.bones.len(), 4);
        assert_eq!(ch.skeleton.bones[1].parent, 0);
        assert_eq!(ch.skeleton.bones[3].name, "ut_righthand");
        assert_eq!(ch.skeleton.bones[3].parent, 2);

        let yaw = [[0., -1., 0.], [1., 0., 0.], [0., 0., 1.]];
        let ok2 = ensure_weapon_grip_bone(&mut ch, yaw, [0.; 3]);
        assert!(ok2);
        assert_eq!(
            ch.skeleton
                .bones
                .iter()
                .filter(|b| b.name.eq_ignore_ascii_case("ut_righthand"))
                .count(),
            1
        );
    }

    #[test]
    fn measure_stock_baseline_errors_without_right_hand() {
        let mut stock = IrCharacter::new("no_hand");
        stock.skeleton.add_bone(IrBone::new("Bip01 Pelvis", -1));
        let mut v = IrVertex::new([0.0, 0.0, 50.0], [0.0, 0.0]);
        v.influences.push(IrInfluence {
            bone: 0,
            weight: 1.0,
        });
        stock.mesh.add_vertex(v);
        stock.sync_mesh_skeleton();
        assert!(measure_stock_baseline(&stock).is_err());
    }

    #[test]
    fn ground_sequence_to_floor_creates_missing_root_track() {
        let mut ch = IrCharacter::new("ground_test");
        let mut root = IrBone::new("Bip01", -1);
        root.bind_translation = [0.0, 0.0, 10.0];
        ch.skeleton.add_bone(root);
        let mut v = IrVertex::new([0.0, 0.0, 10.0], [0.0, 0.0]);
        v.influences.push(IrInfluence {
            bone: 0,
            weight: 1.0,
        });
        ch.mesh.add_vertex(v);
        ch.sync_mesh_skeleton();

        let mut seq = IrAnimSequence {
            name: "Idle_Rifle".into(),
            rate: 30.0,
            num_frames: 2,
            tracks: Vec::new(),
            notifies: Vec::new(),
            curves: Vec::new(),
        };
        ground_sequence_to_floor(&ch.mesh, &mut seq, 0.0);
        assert_eq!(seq.tracks.len(), 1);
        assert_eq!(seq.tracks[0].bone, 0);
        let bind_g = eval_world_bind_transforms(&ch.skeleton, SkeletonConvention::LegacyUnreal);
        let pose_g =
            eval_world_frame_transforms(&ch.skeleton, &seq, 0, SkeletonConvention::LegacyUnreal);
        let posed = eval_lbs_mesh(&ch.mesh, &bind_g, &pose_g);
        assert!((posed[0][2] - 0.0).abs() < 1e-4, "z={}", posed[0][2]);
    }

    #[test]
    fn precision_enum_parse_helpers() {
        assert_eq!(
            PrecisionSourceEngine::parse("ue1"),
            Some(PrecisionSourceEngine::Ue1)
        );
        assert_eq!(
            PrecisionSourceEngine::parse("UT99"),
            Some(PrecisionSourceEngine::Ue1)
        );
        for alias in ["ue2", "uc1", "uc2", "unreal2", "u2", "ut2004"] {
            assert_eq!(
                PrecisionSourceEngine::parse(alias),
                Some(PrecisionSourceEngine::Ue2),
                "{alias}"
            );
        }
        assert_eq!(
            PrecisionSourceEngine::parse("ue3"),
            Some(PrecisionSourceEngine::Ue3)
        );
        assert_eq!(
            PrecisionSourceEngine::parse("ut3"),
            Some(PrecisionSourceEngine::Ue3)
        );
        assert_eq!(
            PrecisionSourceEngine::parse("ue4"),
            Some(PrecisionSourceEngine::Ue4)
        );
        assert_eq!(
            PrecisionSourceEngine::parse(" UE5 "),
            Some(PrecisionSourceEngine::Ue5)
        );
        assert_eq!(PrecisionSourceEngine::parse("unknown"), None);

        assert_eq!(
            PrecisionPortMode::parse("auto"),
            Some(PrecisionPortMode::Auto)
        );
        for alias in ["rebind", "b1", "rebind-to-target"] {
            assert_eq!(
                PrecisionPortMode::parse(alias),
                Some(PrecisionPortMode::RebindToTarget),
                "{alias}"
            );
        }
        for alias in ["preserve", "b2", "preserve-source-rig"] {
            assert_eq!(
                PrecisionPortMode::parse(alias),
                Some(PrecisionPortMode::PreserveSourceRig),
                "{alias}"
            );
        }
        assert_eq!(PrecisionPortMode::parse("bogus"), None);
    }

    #[test]
    fn stage_precision_port_emits_psk_psa_uc_upl_and_report() {
        let mut ch = IrCharacter::new("FemaleHero");
        ch.skeleton.add_bone(IrBone::new("Bip01 Pelvis", -1));
        ch.skeleton.add_bone(IrBone::new("Bip01 Spine2", 0));
        ch.skeleton.add_bone(IrBone::new("Bip01 Head", 1));
        ch.skeleton.add_bone(IrBone::new("Bip01 R Hand", 1));
        ch.skeleton.add_bone(IrBone::new("ut_righthand", 3));

        let extra_tags = [
            ("bip01 l hand", "b_LeftHand"),
            ("lfoot", "b_LeftFoot"),
            ("rfoot", "b_RightFoot"),
            ("lshoulder", "b_LeftClavicle"),
            ("rshoulder", "b_RightClavicle"),
            ("spine", "Bip01 Spine2"),
            ("lthigh", "b_LeftThigh"),
            ("rthigh", "b_RightThigh"),
            ("lfarm", "b_LeftForeArm"),
            ("rfarm", "b_RightForeArm"),
        ];
        for (tag, name) in extra_tags {
            if tag != "spine" {
                ch.skeleton.add_bone(IrBone::new(name, 1));
            }
        }

        for p in [[0.0, 0.0, -45.0], [10.0, 0.0, 45.0], [0.0, 10.0, 45.0]] {
            let mut v = IrVertex::new(p, [0.0, 0.0]);
            v.influences.push(IrInfluence {
                bone: 0,
                weight: 1.0,
            });
            ch.mesh.add_vertex(v);
        }
        ch.mesh.indices = vec![0, 1, 2];
        ch.mesh.sections.push(crate::ir::IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        });
        ch.mesh.materials.push(crate::ir::IrMeshMaterial::default());
        ch.animations.push(IrAnimSequence {
            name: "Idle_Rifle".into(),
            rate: 30.0,
            num_frames: 2,
            tracks: vec![IrBoneTrack {
                bone: 0,
                times: vec![0.0, 1.0 / 30.0],
                rotations: vec![QUAT_IDENTITY, QUAT_IDENTITY],
                translations: vec![[0.0; 3]; 2],
                scales: Vec::new(),
            }],
            notifies: vec![],
            curves: Vec::new(),
        });
        ch.sync_mesh_skeleton();

        let report = evaluate_precision_port(
            &ch.mesh,
            SkeletonConvention::LegacyUnreal,
            &ch.animations,
            Some([1.0, 0.0, 0.0]),
        );
        let output = PrecisionPortOutput {
            engine: PrecisionSourceEngine::Ue5,
            source_name: "FemaleHero".into(),
            mode_used: PrecisionPortMode::RebindToTarget,
            character: ch,
            report,
            scale_applied: 0.5,
            folded_bones: 12,
            retargeted_clips: 1,
            weapon_grip_solved: true,
        };

        let staged = stage_precision_port_to_ut2004(
            output,
            None,
            "TestPrecChar",
            None,
            Some("HumanFemaleA.MercFemaleA"),
            None,
            &[],
        )
        .expect("stage_precision_port_to_ut2004");

        assert!(staged
            .files
            .contains_key(Path::new("TestPrecChar/Models/TestPrecChar.psk")));
        assert!(staged
            .files
            .contains_key(Path::new("TestPrecChar/Models/TestPrecChar.psa")));
        let uc = String::from_utf8_lossy(
            staged
                .files
                .get(Path::new("TestPrecChar/Classes/TestPrecChar.uc"))
                .expect(".uc"),
        );
        assert!(
            uc.contains("#exec MESH ORIGIN MESH=TestPrecCharMesh")
                && uc.contains("#exec MESH SCALE MESH=TestPrecCharMesh X=1 Y=1 Z=1"),
            "missing explicit MESH ORIGIN/SCALE in:\n{uc}"
        );
        assert!(
            uc.contains("#exec MESH ATTACHNAME")
                && uc.contains("BONE=\"ut_righthand\"")
                && uc.contains("TAG=\"righthand\""),
            "missing righthand ATTACHNAME in:\n{uc}"
        );
        assert!(
            uc.contains("BONE=\"Bip01 Head\"") && uc.contains("TAG=\"head\""),
            "missing head ATTACHNAME in:\n{uc}"
        );
        assert!(
            uc.contains("BONE=\"Bip01 Spine2\"") && uc.contains("TAG=\"back\""),
            "missing back ATTACHNAME in:\n{uc}"
        );

        for (tag, bone) in extra_tags {
            assert!(
                uc.contains(&format!("BONE=\"{bone}\" TAG=\"{tag}\"")),
                "{uc}"
            );
        }

        let upl = String::from_utf8_lossy(
            staged
                .files
                .get(Path::new("System/TestPrecChar.upl"))
                .expect(".upl"),
        );
        assert!(upl.contains("DefaultName=\"TestPrecChar\""), "{upl}");
        assert!(upl.contains("Sex=Female"), "{upl}");

        let report_bytes = staged
            .files
            .get(Path::new("port_report.json"))
            .expect("port_report.json");
        let report_json: serde_json::Value =
            serde_json::from_slice(report_bytes).expect("valid port_report.json");
        assert_eq!(report_json["package_name"], "TestPrecChar");
        assert_eq!(report_json["engine"], "Ue5");
        assert_eq!(report_json["mode_used"], "RebindToTarget");
        assert_eq!(report_json["folded_bones"], 12);
        assert_eq!(report_json["weapon_grip_solved"], true);
    }

    #[test]
    fn stage_precision_scans_all_upls_suffixes_incrementally_and_builds_auto_ragdoll() {
        let tmp =
            std::env::temp_dir().join(format!("unrealizer-prec-stage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("System")).unwrap();
        std::fs::create_dir_all(tmp.join("KarmaData")).unwrap();
        std::fs::write(
            tmp.join("System/CustomModRoster.upl"),
            "[Public]\nPlayer=(DefaultName=\"TestDup\")\nPlayer=(DefaultName=\"TestDup_UE5\")\nPlayer=(DefaultName=\"TestDup_UE5_2\")\n",
        )
        .unwrap();

        let mut ch = IrCharacter::new("TestDup");
        let add_bone = |ch: &mut IrCharacter, name: &str, p: i32, t: [f32; 3]| {
            let mut b = IrBone::new(name, p);
            b.bind_translation = t;
            ch.skeleton.add_bone(b);
        };
        add_bone(&mut ch, "b_Hips", -1, [0.0, 0.0, 40.0]);
        add_bone(&mut ch, "b_Spine", 0, [0.0, 0.0, 20.0]);
        add_bone(&mut ch, "b_Head", 1, [0.0, 0.0, 20.0]);
        add_bone(&mut ch, "b_RightArm", 1, [0.0, -15.0, 0.0]);
        add_bone(&mut ch, "b_RightHand", 3, [0.0, -15.0, 0.0]);
        add_bone(&mut ch, "ut_righthand", 4, [0.0, 0.0, 0.0]);
        add_bone(&mut ch, "b_LeftArm", 1, [0.0, 15.0, 0.0]);
        add_bone(&mut ch, "b_LeftHand", 6, [0.0, 15.0, 0.0]);
        add_bone(&mut ch, "b_LeftThigh", 0, [0.0, 8.0, -15.0]);
        add_bone(&mut ch, "b_LeftCalf", 8, [0.0, 0.0, -15.0]);

        for p in [[0.0, 0.0, -45.0], [10.0, 0.0, 45.0], [0.0, 10.0, 45.0]] {
            let mut v = IrVertex::new(p, [0.0, 0.0]);
            v.influences.push(IrInfluence {
                bone: 0,
                weight: 1.0,
            });
            ch.mesh.add_vertex(v);
        }
        ch.mesh.indices = vec![0, 1, 2];
        ch.mesh.sections.push(crate::ir::IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        });
        ch.mesh.materials.push(crate::ir::IrMeshMaterial::default());
        ch.sync_mesh_skeleton();

        let report = evaluate_precision_port(
            &ch.mesh,
            SkeletonConvention::LegacyUnreal,
            &ch.animations,
            Some([1.0, 0.0, 0.0]),
        );
        let output = PrecisionPortOutput {
            engine: PrecisionSourceEngine::Ue5,
            source_name: "TestDup".into(),
            mode_used: PrecisionPortMode::PreserveSourceRig,
            character: ch,
            report,
            scale_applied: 1.0,
            folded_bones: 0,
            retargeted_clips: 0,
            weapon_grip_solved: true,
        };

        let staged = stage_precision_port_to_ut2004(
            output.clone(),
            None,
            "TestDup",
            Some(&tmp),
            None,
            None,
            &[],
        )
        .expect("stage_precision_port_to_ut2004");

        assert_eq!(staged.summary.display_name, "TestDup_UE5_3");
        assert!(
            staged.files.contains_key(Path::new("KarmaData/TestDup.ka")),
            "expected auto-generated KarmaData/TestDup.ka, notes={:?}",
            staged.summary.notes
        );
        let upl = String::from_utf8_lossy(
            staged
                .files
                .get(Path::new("System/TestDup.upl"))
                .expect(".upl"),
        );
        assert!(upl.contains("DefaultName=\"TestDup_UE5_3\""), "{upl}");
        assert!(upl.contains("Species=TestDup.TestDupSpecies,"), "{upl}");
        let own_species =
            String::from_utf8_lossy(&staged.files[Path::new("TestDup/Classes/TestDupSpecies.uc")]);
        let species = &own_species;
        assert!(species.contains("if (!Super.Setup(P, rec))"));
        assert!(species
            .contains("if (P.RagdollOverride ~= \"TestDup\")\n        P.SkeletonMesh = None;"));
        assert!(!species.contains("MaleVoice="));
        assert!(upl.contains("Ragdoll=TestDup"), "{upl}");

        let ka = Path::new("KarmaData/TestDup.ka");
        std::fs::write(tmp.join(ka), &staged.files[ka]).unwrap();
        let rags = super::super::ragdoll::installed(&tmp);
        let bones: Vec<_> = output
            .character
            .skeleton
            .bones
            .iter()
            .map(|b| b.name.clone())
            .collect();
        assert!(super::super::ragdoll::choose(&rags, &bones, &[]).is_some());

        // Another package that takes this ragdoll needs the same guard.
        let borrowed = stage_precision_port_to_ut2004(
            output.clone(),
            None,
            "OtherHero",
            Some(&tmp),
            None,
            None,
            &[],
        )
        .unwrap();
        assert!(!borrowed
            .files
            .contains_key(Path::new("KarmaData/OtherHero.ka")));
        let species = String::from_utf8_lossy(
            &borrowed.files[Path::new("OtherHero/Classes/OtherHeroSpecies.uc")],
        );
        assert!(
            species.contains("P.RagdollOverride ~= \"TestDup\""),
            "{species}"
        );

        let rebuilt =
            stage_precision_port_to_ut2004(output, None, "TestDup", Some(&tmp), None, None, &[])
                .unwrap();
        assert!(rebuilt.files.contains_key(ka));
        assert_eq!(
            rebuilt.files[Path::new("TestDup/Classes/TestDupSpecies.uc")],
            own_species.as_bytes()
        );
        assert_eq!(
            rebuilt.files[Path::new("System/TestDup.upl")],
            upl.as_bytes()
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn uc_bone_name_validation_and_attach_placement() {
        assert!(is_safe_uc_bone_name("ut_righthand"));
        assert!(is_safe_uc_bone_name("Bip01 Head"));
        assert!(is_safe_uc_bone_name("ValveBiped.Bip01_R_Hand"));
        assert!(!is_safe_uc_bone_name(""));
        assert!(!is_safe_uc_bone_name(" leading"));
        assert!(!is_safe_uc_bone_name("bad\"quote"));
        assert!(!is_safe_uc_bone_name("bad\nnewline"));
        assert!(!is_safe_uc_bone_name("bad;semicolon"));

        let mut notes = Vec::new();
        let lower_uc =
            "class X extends Object;\n#exec mesh modelimport MESH=XMesh\n#exec TEXTURE IMPORT\n";
        let out_ci =
            insert_attach_block_in_uc(lower_uc, "#exec MESH ATTACHNAME LINE\n", &mut notes);
        let mi_idx = out_ci.find("#exec mesh modelimport").unwrap();
        let att_idx = out_ci.find("#exec MESH ATTACHNAME LINE").unwrap();
        let tex_idx = out_ci.find("#exec TEXTURE IMPORT").unwrap();
        assert!(mi_idx < att_idx && att_idx < tex_idx, "{out_ci}");

        let mut notes2 = Vec::new();
        let dp_uc = "class X extends Object;\ndefaultproperties\n{\n}\n";
        let out_dp = insert_attach_block_in_uc(dp_uc, "#exec MESH ATTACHNAME LINE\n", &mut notes2);
        assert!(
            out_dp.find("#exec MESH ATTACHNAME LINE").unwrap()
                < out_dp.find("defaultproperties").unwrap(),
            "{out_dp}"
        );
        assert!(notes2
            .iter()
            .any(|n| n.contains("before defaultproperties")));
    }

    #[test]
    fn ensure_weapon_grip_prefers_ut_righthand_over_bone_weapon() {
        let mut ch = IrCharacter::new("both_weapon_bones");
        ch.skeleton.add_bone(IrBone::new("Bip01 Pelvis", -1));
        let mut hand = IrBone::new("Bip01 R Hand", 0);
        hand.bind_translation = [0.0, -10.0, 10.0];
        ch.skeleton.add_bone(hand);
        ch.skeleton.add_bone(IrBone::new("Bone_weapon", 1));
        ch.skeleton.add_bone(IrBone::new("ut_righthand", 1));
        let mut v = IrVertex::new([0.0, -10.0, 10.0], [0.0, 0.0]);
        v.influences.push(IrInfluence {
            bone: 1,
            weight: 1.0,
        });
        ch.mesh.add_vertex(v);
        ch.sync_mesh_skeleton();

        // A quarter turn about X leaves X unchanged but rotates the barrel.
        let stock = [[1., 0., 0.], [0., 0., -1.], [0., 1., 0.]];
        let mut reference = ch.clone();
        reference.skeleton.bones[3].bind_rotation =
            local_to_stored_quat(mat3_to_quat(&stock), 3, SkeletonConvention::LegacyUnreal);
        reference.sync_mesh_skeleton();
        let baseline = measure_stock_baseline(&reference).unwrap();
        ch.skeleton.bones[1].bind_rotation = quat_normalize([0., 0., 1., 1.]);
        assert!(ensure_weapon_grip_bone(
            &mut ch,
            baseline.weapon_rotation,
            baseline.weapon_offset
        ));
        let pose = idle_pose(&ch);
        for idx in [2, 3] {
            assert!(quat_angle_deg(mat3_to_quat(&pose[idx].0), mat3_to_quat(&stock)) < 0.01);
        }
        assert_eq!(find_weapon_bone_idx(&ch.mesh), Some(3));
        assert_eq!(ch.skeleton.bones[3].name, "ut_righthand");
    }
}
