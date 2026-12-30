// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Per-game source adapters for porting characters into UT2004.
//!
//! Phase 2 implements the UC1 (Xbox UE2 v119) and UC2 (Xbox UE2.5 v140–151)
//! adapters, normalizing each game's container, mesh-splitting, skin-lookup,
//! socket, and animation quirks into a clean [`PortSourceBundle`] consumed by
//! the shared UT2004 mathematical calibration engine.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::Serialize;

use crate::archive::umod::read_umod;
use crate::assets::common::export_class_name;
use crate::assets::{ue2, ue3};
use crate::convert::character::{
    load_golem_closure, load_ue2_closure, load_ue3_closure, note_skipped_xpr_animation,
};
use crate::error::{ParseError, Result};
use crate::games::ut2004::AnimationLink;
use crate::ir::closure::{CharacterClosure, CharacterSource};
use crate::ir::fidelity::FidelitySeverity;
use crate::ir::material::PF_ALPHA_BLEND;
use crate::ir::{IrBone, IrBoneTrack, IrInfluence, IrMeshMaterial, IrMeshSection, IrVertex};
use crate::package::{EngineGeneration, Package};

use super::pose::Q_IDENTITY;
use super::ut99::load_ut99_source;
use super::verify::classify_bone;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceGame {
    Ut99,
    Uc1,
    Uc2,
    Unreal2,
    Ut3,
    Ue2Generic,
}

/// An `#exec MESH ATTACHNAME` directive emitted into the generated `.uc`
/// import script (e.g. UC2 left-hand akimbo socket override).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AttachTag {
    pub bone: String,
    pub tag: String,
    /// Optional `YAW/PITCH/ROLL` (0..255 = 0..360 degrees) of the socket in
    /// the bone's frame.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rot: Option<(i32, i32, i32)>,
}

/// Normalized source character ready for shared UT2004 mathematical calibration.
pub struct PortSourceBundle {
    pub game: SourceGame,
    pub closure: CharacterClosure,
    pub attach_tags: Vec<AttachTag>,
    /// Optional stock UT2004 animation link (used when a UT99 vertex mesh is
    /// auto-rigged directly onto a stock UT2004 donor skeleton).
    pub stock_anim_link: Option<AnimationLink>,
    pub notes: Vec<String>,
}

/// Classify a parsed UE2 package as UC1, UC2, or generic UE2.
pub fn detect_ue2_source_game(pkg: &Package) -> SourceGame {
    if pkg.header.generation == EngineGeneration::Ue2
        && (pkg.header.version >= 140 || pkg.header.uses_int32_indices())
    {
        SourceGame::Uc2
    } else if pkg.header.generation == EngineGeneration::Ue2
        && pkg.header.version == 119
        && matches!(pkg.header.licensee_version, 28..=30)
    {
        SourceGame::Uc1
    } else {
        SourceGame::Ue2Generic
    }
}

/// Load a UC1 character from either a loose `.ukx` package or directly from
/// `XBoxGame.umd` (plain UMOD container holding whole v119 packages).
///
/// When `source_path` is a `.umd` / `.umod`, `package_in_umod` selects the
/// internal `.ukx` (e.g. `HumanFemaleA.ukx`); if omitted, the first `.ukx`
/// containing `mesh_name` (or the first character `.ukx`) is chosen, and
/// `PlayerSkins.utx` inside the same container is loaded automatically.
pub fn load_uc1_source(
    source_path: &Path,
    package_in_umod: Option<&str>,
    mesh_name: Option<&str>,
    extra_skin_paths: &[std::path::PathBuf],
) -> Result<PortSourceBundle> {
    let ext = source_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut owned_skins: Vec<Vec<u8>> = Vec::new();
    for p in extra_skin_paths {
        if let Ok(b) = std::fs::read(p) {
            owned_skins.push(b);
        }
    }

    let (pkg_bytes, source_label, pkg_stem, notes) = if ext == "umd" || ext == "umod" {
        let umod_bytes = std::fs::read(source_path)?;
        let archive = read_umod(&umod_bytes)?;
        let mut notes = vec![format!(
            "unpacked in-memory from UMOD container {} ({} entries)",
            source_path.display(),
            archive.entries.len()
        )];

        let slice_entry = |entry: &crate::archive::umod::UmodEntry| -> Result<Vec<u8>> {
            let start = entry.offset as usize;
            let end = start.saturating_add(entry.size as usize);
            umod_bytes
                .get(start..end)
                .map(|s| s.to_vec())
                .ok_or_else(|| ParseError::InvalidData {
                    offset: entry.offset as u64,
                    message: format!("UMOD entry {} out of bounds", entry.name),
                })
        };

        // Auto-load PlayerSkins.utx from the same UMOD if present.
        if let Some(skin_entry) = archive.entries.iter().find(|e| {
            e.name
                .replace('\\', "/")
                .rsplit('/')
                .next()
                .is_some_and(|f| f.eq_ignore_ascii_case("PlayerSkins.utx"))
        }) {
            if let Ok(sb) = slice_entry(skin_entry) {
                owned_skins.push(sb);
                notes.push(format!("auto-loaded {} from container", skin_entry.name));
            }
        }

        let target_entry = if let Some(wanted) = package_in_umod {
            archive
                .entries
                .iter()
                .find(|e| {
                    let norm = e.name.replace('\\', "/");
                    norm.eq_ignore_ascii_case(wanted)
                        || norm
                            .rsplit('/')
                            .next()
                            .is_some_and(|f| f.eq_ignore_ascii_case(wanted))
                })
                .ok_or_else(|| {
                    ParseError::Unsupported(format!(
                        "package {wanted} not found inside {}",
                        source_path.display()
                    ))
                })?
        } else if let Some(wanted_mesh) = mesh_name {
            archive
                .entries
                .iter()
                .filter(|e| e.name.to_ascii_lowercase().ends_with(".ukx"))
                .find(|e| {
                    slice_entry(e)
                        .ok()
                        .and_then(|b| Package::parse(&b).ok())
                        .is_some_and(|p| {
                            p.exports.iter().any(|ex| {
                                ex.object_name.eq_ignore_ascii_case(wanted_mesh)
                                    && export_class_name(&p, ex)
                                        .eq_ignore_ascii_case("SkeletalMesh")
                            })
                        })
                })
                .ok_or_else(|| {
                    ParseError::Unsupported(format!(
                        "no .ukx inside {} contains SkeletalMesh {wanted_mesh}",
                        source_path.display()
                    ))
                })?
        } else {
            archive
                .entries
                .iter()
                .find(|e| e.name.to_ascii_lowercase().ends_with(".ukx"))
                .ok_or_else(|| {
                    ParseError::Unsupported(format!(
                        "no .ukx character package found inside {}",
                        source_path.display()
                    ))
                })?
        };
        let bytes = slice_entry(target_entry)?;
        let label = format!("{}::{}", source_path.display(), target_entry.name);
        let stem = target_entry
            .name
            .replace('\\', "/")
            .rsplit('/')
            .next()
            .unwrap_or(&target_entry.name)
            .split('.')
            .next()
            .unwrap_or("UC1Package")
            .to_string();
        (bytes, label, stem, notes)
    } else {
        let bytes = std::fs::read(source_path)?;
        // Auto-pick sibling PlayerSkins.utx if no skins were passed.
        if owned_skins.is_empty() {
            if let Some(parent) = source_path.parent() {
                for cand in [
                    parent.join("PlayerSkins.utx"),
                    parent.join("..").join("Textures").join("PlayerSkins.utx"),
                ] {
                    if cand.is_file() {
                        if let Ok(b) = std::fs::read(&cand) {
                            owned_skins.push(b);
                            break;
                        }
                    }
                }
            }
        }
        let stem = source_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("UC1Package")
            .to_string();
        (bytes, source_path.display().to_string(), stem, Vec::new())
    };

    let pkg = Package::parse(&pkg_bytes)?;
    let parsed_skins: Vec<(Package, &[u8])> = owned_skins
        .iter()
        .filter_map(|b| Package::parse(b).ok().map(|p| (p, b.as_slice())))
        .collect();
    let skin_refs: Vec<(&Package, &[u8])> = parsed_skins.iter().map(|(p, b)| (p, *b)).collect();

    let source = CharacterSource::Ue2Package {
        path: source_label,
        package_name: pkg_stem,
        object_name: mesh_name.map(String::from),
    };
    let closure = load_ue2_closure(source, &pkg, &pkg_bytes, mesh_name, &skin_refs)?;

    Ok(PortSourceBundle {
        game: SourceGame::Uc1,
        closure,
        attach_tags: Vec::new(),
        stock_anim_link: None,
        notes,
    })
}

/// Known UC2 `Body -> Head` default pairings when `--head` is not passed
/// explicitly (case-insensitive).
fn default_uc2_head_for_body(body: &str, available_meshes: &[String]) -> Option<String> {
    let lower = body.to_ascii_lowercase();
    let explicit: Option<&str> = match lower.as_str() {
        "nf_body" => Some("NF_Head_Selket"),
        "nm_body" => Some("NM_Head_Anubis"),
        _ => None,
    };
    if let Some(name) = explicit {
        if let Some(found) = available_meshes
            .iter()
            .find(|m| m.eq_ignore_ascii_case(name))
        {
            return Some(found.clone());
        }
    }
    if let Some(stem) = lower.strip_suffix("_body") {
        let want = format!("{stem}_head");
        if let Some(found) = available_meshes
            .iter()
            .find(|m| m.eq_ignore_ascii_case(&want))
        {
            return Some(found.clone());
        }
    }
    None
}

/// Load a UC2 character from a `.ukx` package, optionally merging its split
/// `*_Head` mesh onto the `*_Body` skeleton (Body -> slot 0, Head -> slot 1),
/// resolving `T_CharacterSkins.utx` automatically, detecting the real left-hand
/// bone for UT2004 akimbo Assault Rifles, and overlaying secondary hair tracks
/// onto menu idle animations when present.
pub fn load_uc2_source(
    source_path: &Path,
    body_mesh: Option<&str>,
    head_mesh: Option<&str>,
    no_auto_head: bool,
    extra_skin_paths: &[std::path::PathBuf],
) -> Result<PortSourceBundle> {
    let pkg_bytes = std::fs::read(source_path)?;
    let pkg = Package::parse_from_path(&pkg_bytes, source_path)?;

    let mut owned_skins: Vec<Vec<u8>> = Vec::new();
    for p in extra_skin_paths {
        if let Ok(b) = std::fs::read(p) {
            owned_skins.push(b);
        }
    }
    let mut notes = Vec::new();
    // Auto-discover sibling T_CharacterSkins.utx if none supplied.
    if owned_skins.is_empty() {
        if let Some(parent) = source_path.parent() {
            for cand in [
                parent.join("T_CharacterSkins.utx"),
                parent
                    .join("..")
                    .join("Textures")
                    .join("T_CharacterSkins.utx"),
            ] {
                if cand.is_file() {
                    if let Ok(b) = std::fs::read(&cand) {
                        notes.push(format!("auto-loaded UC2 skins from {}", cand.display()));
                        owned_skins.push(b);
                        break;
                    }
                }
            }
        }
    }

    let parsed_skins: Vec<(Package, &[u8])> = owned_skins
        .iter()
        .filter_map(|b| Package::parse(b).ok().map(|p| (p, b.as_slice())))
        .collect();
    let skin_refs: Vec<(&Package, &[u8])> = parsed_skins.iter().map(|(p, b)| (p, *b)).collect();

    let available_meshes: Vec<String> = pkg
        .exports
        .iter()
        .filter(|e| export_class_name(&pkg, e).eq_ignore_ascii_case("SkeletalMesh"))
        .map(|e| e.object_name.clone())
        .collect();

    let pkg_stem = source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("UC2Package")
        .to_string();
    let source = CharacterSource::Ue2Package {
        path: source_path.display().to_string(),
        package_name: pkg_stem.clone(),
        object_name: body_mesh.map(String::from),
    };
    let mut closure = load_ue2_closure(source, &pkg, &pkg_bytes, body_mesh, &skin_refs)?;

    // Merge companion head mesh if explicitly requested or auto-matched.
    let chosen_head = if let Some(h) = head_mesh {
        Some(h.to_string())
    } else if !no_auto_head {
        default_uc2_head_for_body(&closure.character.name, &available_meshes)
    } else {
        None
    };

    if let Some(head_name) = chosen_head {
        if !head_name.eq_ignore_ascii_case(&closure.character.name) {
            let head_source = CharacterSource::Ue2Package {
                path: source_path.display().to_string(),
                package_name: pkg_stem,
                object_name: Some(head_name.clone()),
            };
            let head_closure =
                load_ue2_closure(head_source, &pkg, &pkg_bytes, Some(&head_name), &skin_refs)?;
            let added_verts = head_closure.character.mesh.vertices.len();
            let added_bones = merge_head_closure_into_body(&mut closure, &head_closure);
            notes.push(format!(
                "merged UC2 head mesh {head_name} (+{added_verts} verts, +{added_bones} head-only bones -> slot 1)"
            ));
        }
    }

    // UC2 akimbo left-hand socket override: bind `#exec MESH ATTACHNAME` onto
    // the real left-hand bone so UT2004 AssaultRifle OffhandActor never binds
    // onto a zero-weight helper bone.
    let mut attach_tags = Vec::new();
    if let Some(lhand_bone) = find_uc2_real_left_hand(&closure.character.skeleton.bones) {
        if !lhand_bone.eq_ignore_ascii_case("bip01 l hand") {
            attach_tags.push(AttachTag {
                bone: lhand_bone.clone(),
                tag: "bip01 l hand".into(),
                rot: None,
            });
            notes.push(format!(
                "selected UC2 bone {lhand_bone:?} for the akimbo socket"
            ));
        }
    }

    // Merge the UC2 family's shared *_Common MeshAnimation (e.g. Female_Common,
    // male_common, Skaarj_Common, Nali_Common) so characters linked to a
    // *_Specific set keep full locomotion, jump, weapon, and combat sequences.
    let merged_common = merge_uc2_common_animations(&pkg, &pkg_bytes, &mut closure);
    notes.extend(closure.report.dropped.iter().cloned());
    if merged_common > 0 {
        notes.push(format!(
            "merged {merged_common} base sequence(s) from UC2 family *_Common set"
        ));
    }

    // Alias UC2 sequence names onto UT2004's core xPawn animation slots.
    let aliased = alias_uc2_ut2004_slots(&mut closure.character.animations);
    if aliased > 0 {
        notes.push(format!(
            "mapped {aliased} UT2004 core animation slot(s) from UC2 sequences"
        ));
    }

    // Overlay secondary b_hair* animation tracks onto Idle_Rest AFTER *_Common
    // merge and slot aliasing so Idle_Rest is guaranteed to exist when present
    // (prevents frozen horizontal cable hair in UT2004 SpinnyWeap).
    if let Some(hair_count) = overlay_uc2_menu_hair(&mut closure.character) {
        notes.push(format!(
            "overlaid {hair_count} secondary b_hair* tracks onto Idle_Rest for character-select preview"
        ));
    }

    // Lock non-root/non-pelvis child translations imported from foreign-sized
    // shared UC2 rigs (`*_Common` / `Rifle_Aimed`) back to the character's bind
    // bone length so child joints (e.g. `lefthand`, `spine1`) never detach.
    let locks = lock_uc2_foreign_child_translations(&mut closure.character);
    if locks.triggered_tracks > 0 {
        notes.push(format!(
            "locked {} stretched UC2 child bone track(s) to bind translation after {} outlier sample(s), changing {} key(s) by up to {:.3} UU",
            locks.triggered_tracks, locks.outlier_samples, locks.changed_keys, locks.max_displacement
        ));
    }

    Ok(PortSourceBundle {
        game: SourceGame::Uc2,
        closure,
        attach_tags,
        stock_anim_link: None,
        notes,
    })
}

#[derive(Default)]
struct Uc2TranslationLocks {
    triggered_tracks: usize,
    outlier_samples: usize,
    changed_keys: usize,
    max_displacement: f32,
}

/// Lock stretched non-root/non-pelvis UC2 child bone translations (e.g.
/// `lefthand` / `spine1` pulled from foreign-sized `*_Common` donor tracks) back
/// to the skeleton's bind offset whenever they deviate by > 15% and > 2.0 UU.
fn lock_uc2_foreign_child_translations(
    character: &mut crate::ir::IrCharacter,
) -> Uc2TranslationLocks {
    let skel = &character.skeleton;
    let bone_len = |v: [f32; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let keep_animated = |idx: usize| -> bool {
        let Some(b) = skel.bones.get(idx) else {
            return true;
        };
        if b.parent < 0 {
            return true;
        }
        let low = b.name.to_ascii_lowercase();
        low == "root"
            || low == "hips"
            || low == "pelvis"
            || low == "b_root"
            || low == "b_hips"
            || low == "bip01"
            || low.contains("pelvis")
            || low.contains("ik")
    };
    let mut locks = Uc2TranslationLocks::default();
    for seq in &mut character.animations {
        for tr in &mut seq.tracks {
            if keep_animated(tr.bone) || tr.translations.is_empty() {
                continue;
            }
            let bind_t = skel.bones[tr.bone].bind_translation;
            let bind_d = bone_len(bind_t);
            if bind_d <= 2.0 {
                continue;
            }
            let outliers = tr
                .translations
                .iter()
                .filter(|&&t| {
                    let diff = (bone_len(t) - bind_d).abs();
                    diff > 2.0 && diff / bind_d > 0.15
                })
                .count();
            if outliers > 0 {
                locks.triggered_tracks += 1;
                locks.outlier_samples += outliers;
                for &key in &tr.translations {
                    if key != bind_t {
                        locks.changed_keys += 1;
                        let delta = std::array::from_fn(|i| key[i] - bind_t[i]);
                        locks.max_displacement = locks.max_displacement.max(bone_len(delta));
                    }
                }
                tr.translations.fill(bind_t);
            }
        }
    }
    locks
}

/// Merge a UC2 head closure onto a body closure sharing the same base skeleton.
///
/// Body keeps slot `0..B` (typically slot 0); head geometry is appended onto
/// slot `B..` (slot 1 for standard 1-slot UC2 bodies), matching UT2004's
/// `Skins[0] = BodySkin`, `Skins[1] = FaceSkin` layout. Returns the number of
/// extra head-only bones appended to the body skeleton.
pub fn merge_head_closure_into_body(body: &mut CharacterClosure, head: &CharacterClosure) -> usize {
    let mut bone_map: HashMap<String, u32> = body
        .character
        .skeleton
        .bones
        .iter()
        .enumerate()
        .map(|(i, b)| (b.name.to_ascii_lowercase(), i as u32))
        .collect();

    let mut head_to_body_bone: Vec<u32> = Vec::with_capacity(head.character.skeleton.bones.len());
    let mut added_bones = 0usize;
    for hb in &head.character.skeleton.bones {
        let key = hb.name.to_ascii_lowercase();
        if let Some(&idx) = bone_map.get(&key) {
            head_to_body_bone.push(idx);
        } else {
            let parent_idx = if hb.parent >= 0 {
                head_to_body_bone
                    .get(hb.parent as usize)
                    .copied()
                    .map(|p| p as i32)
                    .unwrap_or(0)
            } else {
                0
            };
            let new_idx = body.character.skeleton.bones.len() as u32;
            body.character.skeleton.bones.push(IrBone {
                name: hb.name.clone(),
                parent: parent_idx,
                bind_translation: hb.bind_translation,
                bind_rotation: hb.bind_rotation,
                bind_scale: hb.bind_scale,
            });
            bone_map.insert(key, new_idx);
            head_to_body_bone.push(new_idx);
            added_bones += 1;
        }
    }

    let base_vert = body.character.mesh.vertices.len() as u32;
    let base_index = body.character.mesh.indices.len() as u32;
    let base_mat = body.character.mesh.materials.len().max(1) as i32;

    for v in &head.character.mesh.vertices {
        let influences = v
            .influences
            .iter()
            .map(|inf| IrInfluence {
                bone: head_to_body_bone
                    .get(inf.bone as usize)
                    .copied()
                    .unwrap_or(0),
                weight: inf.weight,
            })
            .collect();
        body.character.mesh.vertices.push(IrVertex {
            position: v.position,
            normal: v.normal,
            uv: v.uv,
            influences,
        });
    }

    for &idx in &head.character.mesh.indices {
        body.character.mesh.indices.push(base_vert + idx);
    }

    // Pad body material/texture arrays so appended head slots stay 1:1 with
    // `body.character.mesh.materials`.
    if body.materials.len() < base_mat as usize {
        body.materials.resize(base_mat as usize, None);
    }
    if body.textures.len() < base_mat as usize {
        body.textures.resize(base_mat as usize, None);
    }
    let head_mat_count = head.character.mesh.materials.len().max(1);
    for m_idx in 0..head_mat_count {
        let mat = head
            .character
            .mesh
            .materials
            .get(m_idx)
            .cloned()
            .unwrap_or(IrMeshMaterial {
                poly_flags: 0,
                texture_ref: 0,
                skin_index: base_mat + m_idx as i32,
            });
        body.character.mesh.materials.push(IrMeshMaterial {
            skin_index: base_mat + m_idx as i32,
            ..mat
        });
        body.materials
            .push(head.materials.get(m_idx).cloned().flatten());
        body.textures
            .push(head.textures.get(m_idx).cloned().flatten());
    }

    // If the body had geometry without explicit sections, preserve all body
    // triangles on slot 0 before appending the head's sections.
    if body.character.mesh.sections.is_empty() && base_index > 0 {
        body.character.mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: base_index,
        });
    }

    if head.character.mesh.sections.is_empty() && !head.character.mesh.indices.is_empty() {
        body.character.mesh.sections.push(IrMeshSection {
            material_index: base_mat,
            first_index: base_index,
            index_count: head.character.mesh.indices.len() as u32,
        });
    } else {
        for s in &head.character.mesh.sections {
            body.character.mesh.sections.push(IrMeshSection {
                material_index: base_mat + s.material_index.max(0),
                first_index: base_index + s.first_index,
                index_count: s.index_count,
            });
        }
    }

    body.character.sync_mesh_skeleton();
    added_bones
}

fn find_uc2_real_left_hand(bones: &[IrBone]) -> Option<String> {
    // Prefer UC2's real skinned left-hand bones over zero-weight helper aliases.
    for preferred in ["nf_b_hand_l", "sk_b_hand_l", "lefthand", "b_armal_hand"] {
        if let Some(b) = bones
            .iter()
            .find(|b| b.name.eq_ignore_ascii_case(preferred))
        {
            return Some(b.name.clone());
        }
    }
    bones
        .iter()
        .find(|b| classify_bone(&b.name) == Some(("hand", 'l')))
        .map(|b| b.name.clone())
}

fn overlay_uc2_menu_hair(character: &mut crate::ir::IrCharacter) -> Option<usize> {
    let hair_bones: HashSet<usize> = character
        .skeleton
        .bones
        .iter()
        .enumerate()
        .filter(|(_, b)| b.name.to_ascii_lowercase().starts_with("b_hair"))
        .map(|(i, _)| i)
        .collect();
    if hair_bones.is_empty() {
        return None;
    }
    let hair_src = character
        .animations
        .iter()
        .find(|a| a.name.to_ascii_lowercase().contains("tentaclehair"))?
        .clone();
    let idle = character
        .animations
        .iter_mut()
        .find(|a| a.name.eq_ignore_ascii_case("Idle_Rest"))?;

    let mut overlaid = 0usize;
    for tr in &hair_src.tracks {
        if !hair_bones.contains(&tr.bone) {
            continue;
        }
        if let Some(dst) = idle.tracks.iter_mut().find(|t| t.bone == tr.bone) {
            *dst = tr.clone();
        } else {
            idle.tracks.push(tr.clone());
        }
        overlaid += 1;
    }
    (overlaid > 0).then_some(overlaid)
}

fn merge_uc2_common_animations(
    pkg: &Package,
    data: &[u8],
    closure: &mut CharacterClosure,
) -> usize {
    let Some(common_export) = pkg.exports.iter().find(|e| {
        export_class_name(pkg, e).eq_ignore_ascii_case("MeshAnimation")
            && e.object_name.to_ascii_lowercase().ends_with("_common")
    }) else {
        return 0;
    };
    let character = &mut closure.character;
    let common_seqs = match ue2::parse_animations_reporting(
        pkg,
        common_export,
        data,
        &character.skeleton,
        &mut closure.report,
    ) {
        Ok(seqs) => seqs,
        Err(ParseError::Uc2ExternalAnimation) => {
            note_skipped_xpr_animation(&mut closure.report, &common_export.object_name, None);
            return 0;
        }
        Err(ParseError::Uc2ExternalAnimationUnreadable(reason)) => {
            note_skipped_xpr_animation(
                &mut closure.report,
                &common_export.object_name,
                Some(&reason),
            );
            return 0;
        }
        Err(err) => {
            // Only this supplemental set is optional. The linked animation
            // was already checked by load_ue2_closure.
            closure.report.loss(
                FidelitySeverity::Lossy,
                "animation",
                format!("Skipped {}: {err}", common_export.object_name),
            );
            return 0;
        }
    };
    append_missing_uc2_sequences(&mut character.animations, common_seqs)
}

fn append_missing_uc2_sequences(
    specific: &mut Vec<crate::ir::IrAnimSequence>,
    common: Vec<crate::ir::IrAnimSequence>,
) -> usize {
    let mut existing: HashSet<_> = specific
        .iter()
        .map(|a| a.name.to_ascii_lowercase())
        .collect();
    let before = specific.len();
    specific.extend(
        common
            .into_iter()
            .filter(|seq| existing.insert(seq.name.to_ascii_lowercase())),
    );
    specific.len() - before
}

/// Authoritative UC2 -> UT2004 core `xPawn` animation slot mapping
/// (`(ut2004_slot, rate_scale, &[uc2_source_candidates...])`).
const UC2_TO_UT2004_SLOTS: &[(&str, f32, &[&str])] = &[
    (
        "Idle_Rest",
        1.0,
        &["Idle_Ready_Rif", "idle_ready", "Idle_Ready_Race"],
    ),
    ("Idle_Rifle", 1.0, &["Idle_Ready_Rif", "idle_ready"]),
    ("Idle_Biggun", 1.0, &["Idle_Ready_Rif", "idle_ready"]),
    ("Rifle_Aimed", 1.0, &["Aim_Straight_Rif", "Idle_Ready_Rif"]),
    (
        "Rifle_Burst",
        1.0,
        &["Fire_Straight_Rif", "Aim_Straight_Rif"],
    ),
    ("Biggun_Aimed", 1.0, &["Aim_Straight_Rif", "Idle_Ready_Rif"]),
    (
        "Biggun_Burst",
        1.0,
        &["Fire_Straight_Rif", "Aim_Straight_Rif"],
    ),
    ("RunF", 1.0, &["Run_Fwd_Rif", "run_fwd", "Run_Fwd_Race"]),
    ("RunB", 1.0, &["Run_Bwd_Rif", "run_bwd", "Run_Bwd_Race"]),
    ("RunL", 1.0, &["Run_Lt_Rif", "Run_Lt_Race"]),
    ("RunR", 1.0, &["Run_Rt_Rif", "Run_Rt_Race"]),
    ("WalkF", 0.55, &["Run_Fwd_Rif", "run_fwd", "Run_Fwd_Race"]),
    ("WalkB", 0.55, &["Run_Bwd_Rif", "run_bwd", "Run_Bwd_Race"]),
    ("WalkL", 0.55, &["Run_Lt_Rif", "Run_Lt_Race"]),
    ("WalkR", 0.55, &["Run_Rt_Rif", "Run_Rt_Race"]),
    ("Crouch", 1.0, &["Crouch_Idle_Rif", "Crouch_Rif"]),
    ("CrouchF", 0.65, &["Crouch_Run_Fwd_Rif"]),
    ("CrouchB", 0.65, &["Crouch_Run_Bwd_Rif"]),
    ("CrouchL", 0.65, &["Crouch_Run_Lt_Rif"]),
    ("CrouchR", 0.65, &["Crouch_Run_Rt_Rif"]),
    ("TurnL", 1.0, &["Run_Lt_Rif", "Run_Lt_Race", "Run_Fwd_Rif"]),
    ("TurnR", 1.0, &["Run_Rt_Rif", "Run_Rt_Race", "Run_Fwd_Rif"]),
    ("Jump_Takeoff", 1.0, &["Jump_Up_Race", "Jump_Fwd_Up_Race"]),
    ("Jump_Mid", 1.0, &["Jump_Down_Race", "Jump_Fwd_Down_Race"]),
    ("Jump_Land", 1.0, &["Jump_Land_Race", "Jump_Fwd_Land_Race"]),
    ("DodgeF", 1.0, &["Jump_Fwd_Up_Race", "Dodge_Fwd_Up_Race"]),
    ("DodgeB", 1.0, &["Jump_Bwd_Up_Race", "Dodge_Bwd_Up_Race"]),
    (
        "DodgeL",
        1.0,
        &["Jump_Lt_Up_Race", "Dodge_Lt_Up_Race", "Jump_Fwd_Up_Race"],
    ),
    (
        "DodgeR",
        1.0,
        &["Jump_Rt_Up_Race", "Dodge_Rt_Up_Race", "Jump_Fwd_Up_Race"],
    ),
    (
        "Weapon_Switch",
        1.0,
        &["Wpnswitch_Rif2Rif", "Wpnswitch_Rif2Race"],
    ),
    ("Hit_Head", 1.0, &["Hitreaction", "Hitreaction_Hold"]),
    (
        "Vehicle_Driving",
        1.0,
        &["Bike_Idle", "Idle_Ready_Race", "Idle_Ready_Rif"],
    ),
];

fn alias_uc2_ut2004_slots(anims: &mut Vec<crate::ir::IrAnimSequence>) -> usize {
    let mut added = 0usize;
    let existing: HashSet<String> = anims.iter().map(|a| a.name.to_ascii_lowercase()).collect();
    let mut to_add = Vec::new();
    for &(slot, rate_scale, candidates) in UC2_TO_UT2004_SLOTS {
        if existing.contains(&slot.to_ascii_lowercase()) {
            continue;
        }
        let found = candidates
            .iter()
            .find_map(|cand| anims.iter().find(|a| a.name.eq_ignore_ascii_case(cand)));
        if let Some(src) = found {
            let mut seq = src.clone();
            seq.name = slot.to_string();
            if (rate_scale - 1.0).abs() > 1e-4 {
                let k = rate_scale.max(1.0 / src.rate);
                super::motion::retime_sequence(&mut seq, k);
                seq.rate = seq.rate.max(1.0);
            }
            to_add.push(seq);
            added += 1;
        }
    }
    anims.extend(to_add);
    added
}

/// Diff a UC1 (or UE2) character's sequence names against a stock UT2004
/// baseline animation set, returning the extra sequences unique to the source.
pub fn unique_animation_names(
    source_anims: &[crate::ir::IrAnimSequence],
    stock_anims: &[crate::ir::IrAnimSequence],
) -> Vec<String> {
    let stock: HashSet<String> = stock_anims
        .iter()
        .map(|a| a.name.to_ascii_lowercase())
        .collect();
    let mut unique: Vec<String> = source_anims
        .iter()
        .filter(|a| !stock.contains(&a.name.to_ascii_lowercase()))
        .map(|a| a.name.clone())
        .collect();
    unique.sort();
    unique
}

/// Load an Unreal II / U2XMP Golem `.gem` character (plus optional companion
/// `*Anims.gem` and `.utx` texture packages via `extra_paths`), normalize
/// `Merc *` bones onto UT2004's `Bip01 *` naming convention, and alias U2
/// rifle (`LG`) / locomotion clips onto UT2004 core `xPawn` slots.
pub fn load_unreal2_source(
    source_path: &Path,
    asset_name: Option<&str>,
    extra_paths: &[std::path::PathBuf],
) -> Result<PortSourceBundle> {
    load_golem_source(source_path, asset_name, extra_paths, true)
}

pub(super) fn load_golem_source(
    source_path: &Path,
    asset_name: Option<&str>,
    extra_paths: &[std::path::PathBuf],
    alias_slots: bool,
) -> Result<PortSourceBundle> {
    let data = std::fs::read(source_path)?;
    // `Blueprint#Face` picks which of the blueprint's interchangeable heads
    // to wear (`MercJapMedium_HeadDefault#CaucasianBeard`); the first otherwise.
    let (asset_name, head_pref) = match asset_name.map(|a| a.split_once('#')) {
        Some(Some((a, h))) => (Some(a), Some(h)),
        _ => (asset_name, None),
    };

    let mut gem_buffers: Vec<(std::path::PathBuf, Vec<u8>)> = Vec::new();
    let mut utx_buffers: Vec<Vec<u8>> = Vec::new();
    for p in extra_paths {
        let ext = p
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if let Ok(b) = std::fs::read(p) {
            if ext == "gem" {
                gem_buffers.push((p.clone(), b));
            } else {
                utx_buffers.push(b);
            }
        }
    }
    let extra_gems: Vec<(&Path, &[u8])> = gem_buffers
        .iter()
        .map(|(p, b)| (p.as_path(), b.as_slice()))
        .collect();
    let parsed_skins: Vec<(Package, &[u8])> = utx_buffers
        .iter()
        .filter_map(|b| Package::parse(b).ok().map(|p| (p, b.as_slice())))
        .collect();
    let skin_refs: Vec<(&Package, &[u8])> = parsed_skins.iter().map(|(p, b)| (p, *b)).collect();

    let search_dirs: Vec<std::path::PathBuf> = source_path
        .parent()
        .map(|p| vec![p.to_path_buf()])
        .unwrap_or_default();

    let mut closure = load_golem_closure(
        source_path,
        &data,
        asset_name,
        &extra_gems,
        &skin_refs,
        &search_dirs,
    )?;

    let mut notes = Vec::new();

    // Auto-pair Unreal II `*Body.gem` with sibling `*Head.gem` in the same
    // directory (e.g. `MarineLightBody.gem` + `MarineLightHead.gem`) so U2
    // modular marines ship with their head mesh and face textures attached.
    if let Some(stem) = source_path.file_stem().and_then(|s| s.to_str()) {
        let lower_stem = stem.to_ascii_lowercase();
        // Story/colonist bodies have no `Body` suffix (`ColonistFemale.gem` +
        // `ColonistFemaleHead.gem`; `ColonistMale.gem` + the head its
        // blueprint names, e.g. `ColonistMaleHeadMeyer.gem`).
        let prefix_len = lower_stem
            .strip_suffix("body")
            .map_or(lower_stem.len(), str::len);
        {
            let head_cand = source_path
                .parent()
                .map(|d| d.join(format!("{}Head.gem", &stem[..prefix_len])));
            // The body variant names its own head (`AttachBlueprint` on
            // `Merc Head`, e.g. `MarineLight_HawkDefault` ->
            // `zMarineLightHeadDefaultHawk`); without one, the head file's first.
            let own_head = u2_attached_head(&data, asset_name, &closure.character.name, head_pref);
            // That head may live in a sibling helmet file (`*Helm.gem`).
            let has_bp = |p: &Path, h: &str| {
                std::fs::read(p).is_ok_and(|b| {
                    crate::assets::golem::GolemFile::parse(&b).is_ok_and(|f| {
                        f.objects.iter().any(|o| {
                            o.class_name == "GemBlueprint" && o.name.eq_ignore_ascii_case(h)
                        })
                    })
                })
            };
            let head_cand = match (&own_head, source_path.parent()) {
                (Some(h), Some(dir)) if !head_cand.as_deref().is_some_and(|p| has_bp(p, h)) => {
                    std::fs::read_dir(dir)
                        .ok()
                        .into_iter()
                        .flatten()
                        .filter_map(|e| e.ok().map(|e| e.path()))
                        .filter(|p| {
                            p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gem"))
                                && p != source_path
                        })
                        .find(|p| has_bp(p, h))
                        .or(head_cand)
                }
                _ => head_cand,
            };
            // No `<prefix>Head.gem` and no named head: a numbered sibling
            // (`MercFemHeavyHead01.gem`), whose first blueprint is the default.
            let head_cand = match head_cand {
                Some(p) if !p.is_file() && own_head.is_none() => {
                    let want = format!("{}head", &lower_stem[..prefix_len]);
                    let mut found: Vec<_> = p
                        .parent()
                        .and_then(|d| std::fs::read_dir(d).ok())
                        .into_iter()
                        .flatten()
                        .filter_map(|e| e.ok().map(|e| e.path()))
                        .filter(|c| {
                            c.extension().is_some_and(|x| x.eq_ignore_ascii_case("gem"))
                                && c.file_stem()
                                    .and_then(|s| s.to_str())
                                    .is_some_and(|s| s.to_ascii_lowercase().starts_with(&want))
                        })
                        .collect();
                    found.sort();
                    found.into_iter().next().or(Some(p))
                }
                other => other,
            };
            if let Some(head_path) = head_cand.filter(|p| p.is_file()) {
                if let Ok(head_bytes) = std::fs::read(&head_path) {
                    let head_bp = own_head.as_deref().filter(|h| {
                        crate::assets::golem::GolemFile::parse(&head_bytes).is_ok_and(|f| {
                            f.objects.iter().any(|o| {
                                o.class_name == "GemBlueprint" && o.name.eq_ignore_ascii_case(h)
                            })
                        })
                    });
                    if let Ok(head_closure) = load_golem_closure(
                        &head_path,
                        &head_bytes,
                        head_bp,
                        &[],
                        &skin_refs,
                        &search_dirs,
                    ) {
                        let added_verts = mount_u2_head_onto_body(&mut closure, &head_closure);
                        if added_verts > 0 {
                            notes.push(format!(
                                "auto-mounted Unreal II head {}{} (+{added_verts} verts onto head bone)",
                                head_path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("Head.gem"),
                                head_bp.map(|h| format!(" {h}")).unwrap_or_default()
                            ));
                        }
                    }
                }
            }
        }
    }

    // Golem is Y-up; the loader swaps Y and Z (a mirror), so its triangles
    // reach the IR wound the other way from UE2 meshes. Blender draws both
    // sides and hides it; UT2004 culls back faces and the body draws inside
    // out. Wind them like an Epic .psk (the U2 pack's own meshes, U2XMP).
    flip_winding(&mut closure.character.mesh.indices);

    // Rename Golem `Merc *` bones to UT2004 `Bip01 *` so stock xPawn aim twists
    // and stock Karma ragdolls (`Human.ka`) resolve natively.
    let renamed = rename_golem_merc_to_bip01(&mut closure.character);
    if renamed > 0 {
        notes.push(format!(
            "renamed {renamed} Unreal II Golem bone(s) onto UT2004 Bip01 / Bone_weapon naming"
        ));
    }

    // Alias U2 LG (Large/rifle) & story animations onto UT2004 core slots.
    if alias_slots {
        let aliased = alias_unreal2_ut2004_slots(&mut closure.character.animations);
        if aliased > 0 {
            notes.push(format!(
                "mapped {aliased} UT2004 core animation slot(s) from Unreal II clips (LG stance preferred)"
            ));
        }
    }

    // Unreal II draws some armour parts as see-through energy (the heavy
    // Merc woman's helmet dome and front panel): its `<skin>OpacityFallback`
    // shader blends the skin where the skin's team mask is white. UT2004
    // draws the plain skin solid (a purple blob over her face), so those
    // triangles move to their own copy of the skin drawn alpha-blended.
    if let Some(n) = split_u2_energy_faces(source_path, &mut closure) {
        notes.push(format!(
            "made {n} Unreal II energy-field triangle(s) see-through like Unreal II's opacity shader"
        ));
    }

    // Visors and loose hair: Unreal II's own materials blend these slots by
    // the texture's alpha. Drawn solid, a visor is a black lump that hides
    // the face behind it.
    let glass = blend_u2_glass_slots(&mut closure);
    if !glass.is_empty() {
        notes.push(format!(
            "draws {} see-through, as Unreal II's materials ask",
            glass.join(", ")
        ));
    }

    // ColonistFemale.gem (MarineLightScientistFemaleModel) is UV-mapped to the
    // MarineLight body layout, not ColonistMale's layout (`ScientistBody_White`
    // in GlmCharactersT.utx). JungleT.utx ships the matching `ScientistBody_Dark`
    // texture on the MarineLight UV layout; swap both body/pad slots to it.
    if source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("ColonistFemale"))
    {
        let dark = skin_refs
            .iter()
            .find_map(|(pkg, data)| pkg.texture_by_name("ScientistBody_Dark", data).ok())
            .or_else(|| {
                let jungle = source_path.ancestors().find_map(|d| {
                    let p = d.join("textures/JungleT.utx");
                    p.is_file().then_some(p)
                })?;
                let raw = std::fs::read(&jungle).ok()?;
                let data = Package::decompress_if_compressed(raw).ok()?;
                let pkg = Package::parse(&data).ok()?;
                pkg.texture_by_name("ScientistBody_Dark", &data).ok()
            });
        if let Some(dark_tex) = dark {
            let mut swapped = false;
            for (slot, tex_opt) in closure.textures.iter_mut().enumerate() {
                if let Some(tex) = tex_opt {
                    if tex.name.eq_ignore_ascii_case("ScientistBody_White")
                        || tex.name.eq_ignore_ascii_case("ScientistBody_default")
                    {
                        *tex = dark_tex.clone();
                        if let Some(Some(mat)) = closure.materials.get_mut(slot) {
                            mat.base_color_map = Some(dark_tex.name.clone());
                        }
                        swapped = true;
                    }
                }
            }
            if swapped {
                notes.push(
                    "mapped ColonistFemale body slots to JungleT.utx ScientistBody_Dark (matching MarineLight UV layout)".into(),
                );
            }
        }
    }

    Ok(PortSourceBundle {
        game: SourceGame::Unreal2,
        closure,
        attach_tags: Vec::new(),
        stock_anim_link: None,
        notes,
    })
}

/// Marks the skins of the slots Unreal II alpha-blends as alpha textures. A
/// skin a solid slot also draws keeps its alpha as gloss there, so the
/// blended slot gets its own `<skin>Glass` copy. Returns the skins' names.
fn blend_u2_glass_slots(closure: &mut CharacterClosure) -> Vec<String> {
    let mesh = &closure.character.mesh;
    let drawn = |slot: usize| {
        mesh.sections
            .iter()
            .any(|s| s.index_count > 0 && s.material_index == slot as i32)
    };
    let blended = |slot: usize| mesh.materials[slot].poly_flags & PF_ALPHA_BLEND != 0;
    let mut out = Vec::new();
    let mut changes = Vec::new();
    for slot in (0..mesh.materials.len()).filter(|&s| blended(s) && drawn(s)) {
        let Some(Some(tex)) = closure.textures.get(slot) else {
            continue;
        };
        let opaque = tex
            .mips
            .first()
            .is_none_or(|m| m.pixels.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
        if opaque || tex.alpha_texture {
            continue;
        }
        let shared = (0..mesh.materials.len()).any(|o| {
            !blended(o)
                && drawn(o)
                && closure
                    .textures
                    .get(o)
                    .and_then(Option::as_ref)
                    .is_some_and(|t| t.name == tex.name)
        });
        // A skin with an energy copy (`split_u2_energy_faces`): the slot is
        // the rest of the same plasma shell.
        let energy = closure
            .textures
            .iter()
            .flatten()
            .find(|t| t.name == format!("{}Energy", tex.name));
        let mut glass = energy.unwrap_or(tex).clone();
        glass.alpha_texture = true;
        if shared && energy.is_none() {
            glass.name = format!("{}Glass", tex.name);
        }
        if !out.contains(&glass.name) {
            out.push(glass.name.clone());
        }
        changes.push((slot, glass));
    }
    for (slot, glass) in changes {
        closure.textures[slot] = Some(glass);
    }
    out
}

/// See the call in [`load_unreal2_source`]. Returns the triangles moved.
fn split_u2_energy_faces(source_path: &Path, closure: &mut CharacterClosure) -> Option<usize> {
    // <U2>/Meshes/Characters/<X>/<file>.gem -> <U2>/Textures/MattT.utx
    let root = source_path
        .ancestors()
        .find(|a| {
            a.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("meshes"))
        })?
        .parent()?;
    let tex_dir = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("textures"))
        })?;
    let raw = std::fs::read(tex_dir.join("MattT.utx")).ok()?;
    let data = Package::decompress_if_compressed(raw).ok()?;
    let pkg = Package::parse(&data).ok()?;
    let has = |n: &str| {
        pkg.exports
            .iter()
            .any(|e| e.object_name.eq_ignore_ascii_case(n))
    };
    let mesh = &mut closure.character.mesh;
    let mut moved = 0usize;
    let slot_count = mesh.materials.len();
    for slot in 0..slot_count {
        let Some(Some(tex)) = closure.textures.get(slot).cloned() else {
            continue;
        };
        if !has(&format!("{}OpacityFallback", tex.name)) {
            continue;
        }
        let Some(mask) = [
            format!("{}_Mask", tex.name.replace('_', "")),
            format!("{}Mask", tex.name),
            format!("{}_Mask", tex.name),
        ]
        .into_iter()
        .find_map(|m| pkg.texture_by_name(&m, &data).ok()) else {
            continue;
        };
        let Some(mip) = mask.mips.first() else {
            continue;
        };
        if mip.width == 0 || mip.height == 0 {
            continue;
        }
        let white = |uv: [f32; 2]| {
            let x = ((uv[0].rem_euclid(1.0)) * mip.width as f32) as u32;
            let y = ((uv[1].rem_euclid(1.0)) * mip.height as f32) as u32;
            let i = ((y.min(mip.height - 1) * mip.width + x.min(mip.width - 1)) * 4) as usize;
            mip.pixels.get(i).is_some_and(|&r| r >= 240)
        };
        // New slot: the same skin, alpha-blended. Unreal II's mean opacity
        // (110) goes white under UT2004's 2x lighting and hides her head; the
        // U2 pack's approved plasma is alpha 50 and the colour at 0.72.
        let mut glass = tex.clone();
        glass.name = format!("{}Energy", tex.name);
        glass.alpha_texture = true;
        glass.two_sided = true;
        for m in &mut glass.mips {
            for px in m.pixels.as_chunks_mut::<4>().0 {
                for c in &mut px[..3] {
                    *c = (f32::from(*c) * 0.72) as u8;
                }
                px[3] = 50;
            }
        }
        let new_slot = mesh.materials.len();
        let mut mat = mesh.materials[slot];
        mat.skin_index = new_slot as i32;
        // Every section drawing this skin gives up its energy triangles.
        let mut keep = Vec::with_capacity(mesh.indices.len());
        let mut sections = Vec::new();
        let mut energy: Vec<u32> = Vec::new();
        for sec in mesh.sections.clone() {
            let range = sec.first_index as usize..(sec.first_index + sec.index_count) as usize;
            let tris = mesh.indices[range].to_vec();
            let first = keep.len() as u32;
            for t in tris.as_chunks::<3>().0 {
                let same_skin = closure
                    .textures
                    .get(sec.material_index as usize)
                    .and_then(Option::as_ref)
                    .is_some_and(|x| x.name == tex.name);
                if same_skin && t.iter().all(|&v| white(mesh.vertices[v as usize].uv)) {
                    energy.extend_from_slice(t);
                } else {
                    keep.extend_from_slice(t);
                }
            }
            sections.push(IrMeshSection {
                first_index: first,
                index_count: keep.len() as u32 - first,
                ..sec
            });
        }
        if energy.is_empty() {
            continue;
        }
        moved += energy.len() / 3;
        let first = keep.len() as u32;
        keep.extend_from_slice(&energy);
        sections.retain(|s| s.index_count > 0);
        sections.push(IrMeshSection {
            material_index: new_slot as i32,
            first_index: first,
            index_count: energy.len() as u32,
        });
        mesh.indices = keep;
        mesh.sections = sections;
        mesh.materials.push(mat);
        while closure.textures.len() < new_slot {
            closure.textures.push(None);
        }
        closure.textures.push(Some(glass));
    }
    (moved > 0).then_some(moved)
}

/// The head blueprint an Unreal II body blueprint attaches on its head bone
/// (`AttachBlueprint` with `AttachNode` `Merc Head`), by name.
fn u2_attached_head(
    data: &[u8],
    requested: Option<&str>,
    resolved: &str,
    prefer: Option<&str>,
) -> Option<String> {
    let blueprint = requested.unwrap_or(resolved);
    use crate::assets::golem::{GolemFile, GolemObject, GolemRef};
    let f = GolemFile::parse(data).ok()?;
    let bp = f
        .objects
        .iter()
        .find(|o| o.class_name == "GemBlueprint" && o.name.eq_ignore_ascii_case(blueprint))?;
    // The head a blueprint hangs on `* Head`: its own attachment, else one
    // from the shared blueprints it is built from (`CommonBlueprint`;
    // Unreal II's Merc variants keep their heads there, several to choose
    // from by `Head = ...`).
    let head_of = |o: &GolemObject| -> Option<String> {
        let mut heads = Vec::new();
        for (k, p) in f.obj_props(o) {
            if k != "AttachBlueprint" || p.val_type != 4 {
                continue;
            }
            let node = f
                .obj_props(o)
                .find(|(k2, p2)| *k2 == "AttachNode" && p2.array_index == p.array_index)
                .map(|(_, p2)| f.str_at(p2.val_u32).to_string())
                .unwrap_or_default();
            if !node
                .split('|')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
                .ends_with("head")
            {
                continue;
            }
            let name = match f.resolve_ref(p.val_u32 as i32) {
                GolemRef::Import(i) => f.imports.get(i)?.name.clone(),
                GolemRef::Object(i) => f.objects.get(i)?.name.clone(),
                GolemRef::Null => continue,
            };
            heads.push(name);
        }
        prefer
            .and_then(|w| {
                heads
                    .iter()
                    .find(|h| h.to_ascii_lowercase().ends_with(&w.to_ascii_lowercase()))
                    .cloned()
            })
            .or_else(|| heads.first().cloned())
    };
    head_of(bp).or_else(|| {
        f.obj_props(bp)
            .filter(|(k, p)| *k == "CommonBlueprint" && p.val_type == 4)
            .filter_map(|(_, p)| match f.resolve_ref(p.val_u32 as i32) {
                GolemRef::Object(i) => f.objects.get(i),
                _ => None,
            })
            .find_map(head_of)
    })
}

/// Mount a modular Unreal II Golem `*Head.gem` onto a body closure.
///
/// Golem head parts are stored in body axes centered at the head bone origin
/// `(0, 0, 0)`. Translate every head vertex by `+bind_global[head_bone].t` and
/// weight all head vertices 100% onto the body's `Merc Head` / `Bip01 Head`
/// bone so the head sits cleanly on the neck and follows every body animation.
fn mount_u2_head_onto_body(body: &mut CharacterClosure, head: &CharacterClosure) -> usize {
    let head_bone = body.character.skeleton.bones.iter().position(|b| {
        let n = b.name.to_ascii_lowercase();
        (n.ends_with(" head") || n == "head") && !n.contains("nub")
    });
    let Some(head_bone_idx) = head_bone else {
        return 0;
    };
    let rig = super::pose::Rig::new(&body.character.mesh);
    let head_pos = rig.bind_global[head_bone_idx].t;

    let base_vert = body.character.mesh.vertices.len() as u32;
    let base_index = body.character.mesh.indices.len() as u32;
    let base_mat = body.character.mesh.materials.len() as i32;

    if body.character.mesh.sections.is_empty() && base_index > 0 {
        body.character.mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: base_index,
        });
    }

    for v in &head.character.mesh.vertices {
        let mut nv = v.clone();
        nv.position = [
            v.position[0] + head_pos[0],
            v.position[1] + head_pos[1],
            v.position[2] + head_pos[2],
        ];
        nv.influences = vec![IrInfluence {
            bone: head_bone_idx as u32,
            weight: 1.0,
        }];
        body.character.mesh.vertices.push(nv);
    }

    for &idx in &head.character.mesh.indices {
        body.character.mesh.indices.push(base_vert + idx);
    }

    // Pad body material/texture arrays so appended head slots stay 1:1 with
    // `body.character.mesh.materials`. Reuse an existing body slot when the
    // head uses the exact same texture name (e.g. MarineHeavy head shares
    // `MarineHeavyBody_Default` with slot 0 so team skins color the helmet).
    if body.materials.len() < base_mat as usize {
        body.materials.resize(base_mat as usize, None);
    }
    if body.textures.len() < base_mat as usize {
        body.textures.resize(base_mat as usize, None);
    }
    let head_mat_count = head.character.mesh.materials.len().max(1);
    let mut head_slot_map = Vec::with_capacity(head_mat_count);
    for m_idx in 0..head_mat_count {
        let head_tex = head.textures.get(m_idx).cloned().flatten();
        let head_flags = head
            .character
            .mesh
            .materials
            .get(m_idx)
            .map_or(0, |m| m.poly_flags);
        let reuse = head_tex.as_ref().and_then(|ht| {
            body.textures[..base_mat as usize]
                .iter()
                .enumerate()
                .position(|(i, bt)| {
                    bt.as_ref().is_some_and(|t| {
                        t.name.eq_ignore_ascii_case(&ht.name)
                            && t.alpha_texture == ht.alpha_texture
                            && t.two_sided == ht.two_sided
                    }) && body
                        .character
                        .mesh
                        .materials
                        .get(i)
                        .is_some_and(|m| m.poly_flags == head_flags)
                })
        });
        if let Some(existing) = reuse {
            head_slot_map.push(existing as i32);
            continue;
        }
        let next_slot = body.character.mesh.materials.len() as i32;
        let mat = head
            .character
            .mesh
            .materials
            .get(m_idx)
            .cloned()
            .unwrap_or(IrMeshMaterial {
                poly_flags: 0,
                texture_ref: 0,
                skin_index: next_slot,
            });
        body.character.mesh.materials.push(IrMeshMaterial {
            skin_index: next_slot,
            ..mat
        });
        body.materials
            .push(head.materials.get(m_idx).cloned().flatten());
        body.textures.push(head_tex);
        head_slot_map.push(next_slot);
    }

    if head.character.mesh.sections.is_empty() && !head.character.mesh.indices.is_empty() {
        body.character.mesh.sections.push(IrMeshSection {
            material_index: head_slot_map[0],
            first_index: base_index,
            index_count: head.character.mesh.indices.len() as u32,
        });
    } else {
        for s in &head.character.mesh.sections {
            let mapped = head_slot_map
                .get(s.material_index.max(0) as usize)
                .copied()
                .unwrap_or(head_slot_map[0]);
            body.character.mesh.sections.push(IrMeshSection {
                material_index: mapped,
                first_index: base_index + s.first_index,
                index_count: s.index_count,
            });
        }
    }

    body.character.sync_mesh_skeleton();
    head.character.mesh.vertices.len()
}

fn rename_golem_merc_to_bip01(character: &mut crate::ir::IrCharacter) -> usize {
    let mut renamed = 0usize;
    let mut has_weapon_bone = character
        .skeleton
        .bones
        .iter()
        .any(|b| b.name.eq_ignore_ascii_case("Bone_weapon"));

    // Every Biped bone carries the root's name: `Merc *` on the light and
    // medium bodies, `MercHeavy *` on heavy armour, `Skaarj *` on the Skaarj.
    let root = character
        .skeleton
        .bones
        .first()
        .map(|b| b.name.to_ascii_lowercase())
        .filter(|root| {
            root != "bip01"
                && ["pelvis", "spine", "head", "l thigh", "r thigh"]
                    .iter()
                    .all(|part| {
                        character
                            .skeleton
                            .bones
                            .iter()
                            .any(|b| b.name.to_ascii_lowercase() == format!("{root} {part}"))
                    })
        })
        .unwrap_or_else(|| "merc".into());
    let names: Vec<String> = character
        .skeleton
        .bones
        .iter()
        .map(|b| b.name.to_ascii_lowercase())
        .collect();
    let has = |n: &str| names.iter().any(|x| x == n);
    // Story characters name their bones after themselves under a root of
    // another name (`Aida2` over `Aida Pelvis`, `NeBan ROOT` over
    // `NeBan Pelvis`): take the prefix from the pelvis then, and the first
    // bone becomes `Bip01` whatever it is called.
    let (root, prefix, first_is_root) = if has(&format!("{root} pelvis")) {
        (root.clone(), format!("{root} "), false)
    } else if let Some(p) = names.iter().find_map(|n| {
        let p = n.strip_suffix(" pelvis")?;
        (p != "bip01" && (has(&format!("{p} spine")) || has(&format!("{p} chest"))))
            .then(|| p.to_string())
    }) {
        (p.clone(), format!("{p} "), true)
    } else {
        (root.clone(), format!("{root} "), false)
    };

    for (i, bone) in character.skeleton.bones.iter_mut().enumerate() {
        let lower = bone.name.to_ascii_lowercase();
        if lower == root || (first_is_root && i == 0) {
            bone.name = "Bip01".into();
            renamed += 1;
        } else if lower.starts_with(&prefix) {
            bone.name = format!("Bip01 {}", &bone.name[prefix.len()..]);
            renamed += 1;
        } else if !has_weapon_bone
            && (lower == "handpointr01" || lower == "weaponpoint" || lower == "weaponattach")
        {
            bone.name = "Bone_weapon".into();
            has_weapon_bone = true;
            renamed += 1;
        }
    }
    // UT2004 twists, aims and blends the upper body on `Bip01 Spine` and
    // turns the head on `Bip01 Head`: a lone chest bone is the spine, and a
    // head bone named otherwise (`HeadBase`) is the head.
    if renamed > 0 {
        let lower: Vec<String> = character
            .skeleton
            .bones
            .iter()
            .map(|b| b.name.to_ascii_lowercase())
            .collect();
        let has = |n: &str| lower.iter().any(|x| x == n);
        let rename_to = |from: &str, to: &str| -> Option<usize> {
            (!has(&to.to_ascii_lowercase()))
                .then(|| lower.iter().position(|x| x == from))
                .flatten()
        };
        let spine = rename_to("bip01 chest", "Bip01 Spine");
        let head = rename_to("headbase", "Bip01 Head");
        for (i, to) in [(spine, "Bip01 Spine"), (head, "Bip01 Head")] {
            if let Some(i) = i {
                character.skeleton.bones[i].name = to.into();
                renamed += 1;
            }
        }
        // Story characters such as Neban use space-less `LThigh`/`LCalf`/`LUpperArm`/
        // `LForeArm`/`LHand`/`LClavicle` names and `Dummy LFoot`/`Dummy RFoot`;
        // normalize them onto UT2004 `Bip01 L/R <Part>` names so shared-bone
        // retargeting recognizes the biped limbs without changing proportions.
        const COMPACT_LIMBS: &[(&str, &str)] = &[
            ("clavicle", "Clavicle"),
            ("upperarm", "UpperArm"),
            ("forearm", "Forearm"),
            ("hand", "Hand"),
            ("thigh", "Thigh"),
            ("calf", "Calf"),
            ("foot", "Foot"),
        ];
        let mut present: HashSet<String> = character
            .skeleton
            .bones
            .iter()
            .map(|b| b.name.to_ascii_lowercase())
            .collect();
        for bone in &mut character.skeleton.bones {
            let l = bone.name.to_ascii_lowercase();
            let target = if let Some(rest) = l.strip_prefix("bip01 l") {
                COMPACT_LIMBS
                    .iter()
                    .find(|(k, _)| *k == rest)
                    .map(|(_, canon)| format!("Bip01 L {canon}"))
            } else if let Some(rest) = l.strip_prefix("bip01 r") {
                COMPACT_LIMBS
                    .iter()
                    .find(|(k, _)| *k == rest)
                    .map(|(_, canon)| format!("Bip01 R {canon}"))
            } else if l == "dummy lfoot" {
                Some("Bip01 L Foot".to_string())
            } else if l == "dummy rfoot" {
                Some("Bip01 R Foot".to_string())
            } else {
                None
            };
            if let Some(to) = target {
                let to_lower = to.to_ascii_lowercase();
                if !present.contains(&to_lower) {
                    present.remove(&l);
                    present.insert(to_lower);
                    bone.name = to;
                    renamed += 1;
                }
            }
        }
        character.sync_mesh_skeleton();
    }
    renamed
}

/// Alias Unreal II Golem animation clip names (preferring `LG` rifle stance
/// over `SM` pistol stance, matching the verified `U2ArmorAnims` parity map)
/// onto UT2004 `xPawn` slots.
fn alias_unreal2_ut2004_slots(anims: &mut Vec<crate::ir::IrAnimSequence>) -> usize {
    const U2_SLOTS: &[(&str, &[&str])] = &[
        (
            "Idle_Rest",
            &[
                "IdleWait-IdleWaitBreathe01.LG",
                "IdleWait-IdleWaitFlex01",
                "IdleWaitBreath01LG",
                "IdleWaitBreath01",
                "IdleWait-IdleWait01",
                "Listen02_Front",
                "CommanderIdle01",
                "ToscIdle01",
                "Idle",
                "Stand",
            ],
        ),
        (
            "Idle_Rifle",
            &[
                "Still_FrRp01.LG",
                "AimFrwd_Fr01.LG",
                "IdleWait-IdleWaitBreathe01.LG",
                "IdleWaitBreath01LG",
                "IdleFireLG",
                "IdleLG",
                "IdleWait-IdleWait01",
                "Listen02_Front",
                "CommanderIdle01",
                "ToscIdle01",
                "Idle",
            ],
        ),
        (
            "Idle_Biggun",
            &[
                "AimFrwd_Fr01.SH",
                "AimFrwd_Fr01.LG",
                "Still_FrRp01.LG",
                "IdleWait-IdleWaitBreathe01.LG",
            ],
        ),
        (
            "Idle_Character01",
            &[
                "IdleWait-IdleWaitFlex01",
                "IdleWait-IdleWaitLook01.LG",
                "IdleWait-IdleWaitBreathe01.LG",
            ],
        ),
        (
            "idle_chat",
            &["IdleChat-IdleChat01.LG", "IdleWait-IdleWaitBreathe01.LG"],
        ),
        ("Rifle_Aimed", &["AimFrwd_Fr01.LG", "Still_FrRp01.LG"]),
        ("Rifle_Burst", &["AimFrwd_Fr01.LG", "Still_FrRp01.LG"]),
        ("Biggun_Aimed", &["AimFrwd_Fr01.SH", "AimFrwd_Fr01.LG"]),
        ("Biggun_Burst", &["AimFrwd_Fr01.SH", "AimFrwd_Fr01.LG"]),
        (
            "RunF",
            &[
                "RunFrwd_Fr01.LG",
                "RunFrwdLG",
                "RunFwdLG",
                "RunF",
                "RunFrwd",
            ],
        ),
        (
            "RunB",
            &[
                "RunBack_Fr01.LG",
                "RunBackLG",
                "RunBwdLG",
                "RunB",
                "RunBack",
            ],
        ),
        ("RunL", &["RunLeft_Fr01.LG", "RunLeftLG", "RunL", "RunLeft"]),
        (
            "RunR",
            &[
                "RunRght_Fr01.LG",
                "RunRghtLG",
                "RunRightLG",
                "RunR",
                "RunRght",
            ],
        ),
        (
            "WalkF",
            &[
                "WalkFrwd_Fr01.LG",
                "WalkFrwdLG",
                "WalkFwdLG",
                "WalkF",
                "WalkLookFrwd",
                "Walk04_Steady",
                "SlowWalk",
                "WalkFrwd",
            ],
        ),
        (
            "WalkB",
            &[
                "RunBackHalf01.LG",
                "WalkBack_Fr01.LG",
                "WalkBackLG",
                "WalkBwdLG",
                "WalkB",
                "WalkBack",
            ],
        ),
        (
            "WalkL",
            &[
                "RunLeftHalf_Fr01.LG",
                "WalkLeft_Fr01.LG",
                "WalkLeftLG",
                "WalkL",
                "WalkLookLeft",
                "WalkLeft",
            ],
        ),
        (
            "WalkR",
            &[
                "RunRghtHalf_Fr01.LG",
                "WalkRght_Fr01.LG",
                "WalkRghtLG",
                "WalkRightLG",
                "WalkR",
                "WalkLookRght",
                "WalkRght",
            ],
        ),
        (
            "Crouch",
            &[
                "DuckIdle-DuckBreathe_Fr01.LG",
                "DuckIdle-DuckIdle_Fr01.LG",
                "CrouchIdleLG",
                "CrouchLG",
                "Duck",
                "Stoop",
            ],
        ),
        (
            "CrouchF",
            &[
                "DuckWalk_Fr01.LG",
                "CrouchWalkFrwdLG",
                "CrouchFrwdLG",
                "DuckWalkFrwd",
            ],
        ),
        ("CrouchB", &["DuckWalk_Fr01.LG"]),
        ("CrouchL", &["DuckWalk_Fr01.LG"]),
        ("CrouchR", &["DuckWalk_Fr01.LG"]),
        (
            "Jump_Takeoff",
            &[
                "Jump_Fr01.LG",
                "JumpStartFrwd01.SS",
                "Jump01.LG",
                "JumpStartLG",
                "JumpStart",
            ],
        ),
        (
            "Jump_Mid",
            &[
                "JumpNone01.FT",
                "JumpFrwd01.FT",
                "Jump01.LG",
                "JumpMidLG",
                "JumpMid",
            ],
        ),
        (
            "Jump_Land",
            &[
                "Land_Fr01.LG",
                "LandFrwd01.SS",
                "JumpLandLG",
                "LandLG",
                "JumpLand",
            ],
        ),
        (
            "DodgeF",
            &[
                "DodgeFrwd_Fr01.LG",
                "FlipFrwd01.LG",
                "DodgeFrwdLG",
                "Jump_Fr01.LG",
            ],
        ),
        (
            "DodgeB",
            &[
                "DodgeBack_Fr01.LG",
                "FlipBack01.LG",
                "DodgeBackLG",
                "Jump_Fr01.LG",
            ],
        ),
        (
            "DodgeL",
            &[
                "DodgeLeft_Fr01.LG",
                "FlipLeft01.LG",
                "DodgeLeftLG",
                "RunLeft_Fr01.LG",
            ],
        ),
        (
            "DodgeR",
            &[
                "DodgeRght_Fr01.LG",
                "FlipRght01.LG",
                "DodgeRghtLG",
                "RunRght_Fr01.LG",
            ],
        ),
        ("DoubleJumpF", &["FlipFrwd01.LG", "DodgeFrwd_Fr01.LG"]),
        ("DoubleJumpB", &["FlipBack01.LG", "DodgeBack_Fr01.LG"]),
        ("DoubleJumpL", &["FlipLeft01.LG", "DodgeLeft_Fr01.LG"]),
        ("DoubleJumpR", &["FlipRght01.LG", "DodgeRght_Fr01.LG"]),
        ("WallDodgeF", &["DodgeFrwd_Fr01.LG", "FlipFrwd01.LG"]),
        ("WallDodgeB", &["DodgeBack_Fr01.LG", "FlipBack01.LG"]),
        ("WallDodgeL", &["DodgeLeft_Fr01.LG", "FlipLeft01.LG"]),
        ("WallDodgeR", &["DodgeRght_Fr01.LG", "FlipRght01.LG"]),
        ("TurnL", &["TurnLeft", "Turn_Fr01.LG", "RunLeft_Fr01.LG"]),
        ("TurnR", &["TurnRght", "Turn_Fr01.LG", "RunRght_Fr01.LG"]),
        ("Swim_Tread", &["IdleSwim-Tread_Fr01.LG", "Swim_Fr01.LG"]),
        ("SwimF", &["Swim_Fr01.LG"]),
        ("SwimB", &["Swim_Fr01.LG"]),
        ("SwimL", &["Swim_Fr01.LG"]),
        ("SwimR", &["Swim_Fr01.LG"]),
        ("Weapon_Switch", &["LoadGun01.LG"]),
        ("DeathF", &["Death-DeathFoldF01", "CommanderDeath"]),
        ("DeathB", &["Death-DeathMidHitB01", "DeathFallBack01"]),
        ("DeathL", &["Death-DeathFallL01"]),
        ("DeathR", &["Death-DeathSpinF01"]),
        ("Hit_Head", &["HitHead01.LG"]),
        ("HitF", &["HitGut01.LG"]),
        ("HitB", &["HitGut01.LG"]),
        ("HitL", &["HitLeft01.LG"]),
        ("HitR", &["HitRght01.LG"]),
    ];

    const AMBIGUOUS_SUBSTR_TOKENS: &[&str] = &[
        "runf", "runb", "runl", "runr", "walkf", "walkb", "walkl", "walkr",
    ];
    const NON_STANDING_IDLE_TAGS: &[&str] = &[
        "duck", "crouch", "sit", "backarms", "foldarms", "stance02", "hurt", "console", "artifact",
        "look",
    ];
    let standing_idle_slot = |slot: &str| {
        slot.eq_ignore_ascii_case("Idle_Rest")
            || slot.eq_ignore_ascii_case("Idle_Rifle")
            || slot.eq_ignore_ascii_case("Idle_Biggun")
    };

    let existing: HashSet<String> = anims.iter().map(|a| a.name.to_ascii_lowercase()).collect();
    let mut to_add = Vec::new();
    for &(slot, patterns) in U2_SLOTS {
        if existing.contains(&slot.to_ascii_lowercase()) {
            continue;
        }
        // First try exact case-insensitive match, then substring match (for
        // character-prefixed story clips like `Aidawalklookfrwd`).
        let found = patterns
            .iter()
            .find_map(|pat| anims.iter().find(|a| a.name.eq_ignore_ascii_case(pat)))
            .or_else(|| {
                patterns.iter().find_map(|pat| {
                    let pl = pat.to_ascii_lowercase();
                    if AMBIGUOUS_SUBSTR_TOKENS.contains(&pl.as_str()) {
                        return None;
                    }
                    let check_idle_tags =
                        standing_idle_slot(slot) && (pl == "idle" || pl == "stand");
                    anims.iter().find(|a| {
                        let al = a.name.to_ascii_lowercase();
                        al.contains(&pl)
                            && (!check_idle_tags
                                || !NON_STANDING_IDLE_TAGS.iter().any(|t| al.contains(t)))
                    })
                })
            });
        if let Some(src) = found {
            let mut seq = src.clone();
            seq.name = slot.to_string();
            to_add.push(seq);
        }
    }
    let added = to_add.len();
    anims.extend(to_add);
    added
}

/// UT2004 required alias leaf bones appended onto native UT3 `b_*` skeletons
/// (`(ut2004_alias, &[ut3_parent_candidates])`). Preserves 100% of original UT3
/// vertex weights while enabling stock UT2004 headshots, hitboxes, and sockets.
const UT3_TO_UT2004_ALIAS_BONES: &[(&str, &[&str])] = &[
    ("Bip01", &["b_Hips", "b_Root"]),
    ("bip01 Spine", &["b_Spine", "b_Spine1"]),
    ("Bip01 Head", &["b_Head"]),
    ("head", &["b_Head"]),
    ("spine", &["b_Spine", "b_Spine1"]),
    ("lfarm", &["b_LeftForeArm"]),
    ("rfarm", &["b_RightForeArm"]),
    ("lthigh", &["b_LeftLegUpper", "b_LeftThigh"]),
    ("rthigh", &["b_RightLegUpper", "b_RightThigh"]),
    ("lhand", &["b_LeftHand"]),
    ("rhand", &["b_RightHand"]),
    ("lfoot", &["b_LeftAnkle", "b_LeftFoot"]),
    ("rfoot", &["b_RightAnkle", "b_RightFoot"]),
    ("Bone_weapon", &["b_RightWeapon", "b_RightHand"]),
    ("bip01 l hand", &["b_LeftHand"]),
    ("bip01 r hand", &["b_RightHand"]),
];

/// Load a UT3 (UE3 v512 PC / PS3 / Xbox 360) character from `.upk` / `.xxx`,
/// merge any external UT3 `AnimSet` packages passed via `extra_paths`, map UT3
/// gameplay clips onto UT2004 `xPawn` slots, append UT2004's 16 required alias
/// leaf bones onto its `b_*` rig, and initialize any unkeyed PhysX cloth/hair
/// bones on every animation sequence to their exact `.psk` bind translation.
pub fn load_ut3_source(
    source_path: &Path,
    mesh_name: Option<&str>,
    extra_paths: &[std::path::PathBuf],
) -> Result<PortSourceBundle> {
    load_ut3_source_with_head(source_path, mesh_name, None, extra_paths)
}

fn ut3_trailing_token(name: &str) -> String {
    name.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(|t| t.trim_end_matches(|c: char| c.is_ascii_digit()).to_string())
        .rfind(|t| !t.is_empty())
        .unwrap_or_default()
}

/// True when a UT3 SkeletalMesh name's trailing suffix looks like a modular
/// body part (`Arms01`, `Boots02`, `Head01`, `Torso01`...) rather than a full-body mesh.
fn is_ut3_modular_part_mesh(name: &str) -> bool {
    const PART_TOKENS: &[&str] = &[
        "arms",
        "arm",
        "boots",
        "boot",
        "thighs",
        "thigh",
        "torso",
        "helmet",
        "halfhelmet",
        "head",
        "headunit",
        "facemask",
        "goggles",
        "goggle",
        "shoulders",
        "shoulder",
        "lshopad",
        "rshopad",
        "kneepad",
        "pads",
        "pad",
        "neckstump",
        "chest",
        "hands",
        "hand",
        "legs",
        "leg",
        "feet",
        "foot",
        "backpack",
        "visor",
    ];
    let last = ut3_trailing_token(name);
    PART_TOKENS.contains(&last.as_str())
}

fn pick_default_ut3_body_mesh(meshes: &[String]) -> Option<String> {
    if let Some(full) = meshes.iter().find(|m| !is_ut3_modular_part_mesh(m)) {
        return Some(full.clone());
    }
    // Custom UT3 characters split only into `*_Torso` + `*_Head` (without limb
    // parts like Arms/Boots/Thighs) can default cleanly to the `*_Torso` mesh.
    const LIMB_TOKENS: &[&str] = &[
        "arms", "arm", "boots", "boot", "thighs", "thigh", "legs", "leg", "hands", "hand",
    ];
    let has_limbs = meshes
        .iter()
        .any(|m| LIMB_TOKENS.contains(&ut3_trailing_token(m).as_str()));
    if !has_limbs {
        if let Some(torso) = meshes.iter().find(|m| ut3_trailing_token(m) == "torso") {
            return Some(torso.clone());
        }
    }
    None
}

/// [`load_ut3_source`] plus an optional companion head SkeletalMesh from the same
/// package (UT3 custom characters split into `*_Torso` + `*_Head` parts, each with
/// its own material), merged as slot 1 so UT2004 gets `BodySkin` + `FaceSkin`.
pub fn load_ut3_source_with_head(
    source_path: &Path,
    mesh_name: Option<&str>,
    head_name: Option<&str>,
    extra_paths: &[std::path::PathBuf],
) -> Result<PortSourceBundle> {
    let raw = std::fs::read(source_path)?;
    let data = Package::decompress_if_compressed(raw)?;
    let pkg = Package::parse(&data)?;
    let pkg_stem = source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("UT3Package")
        .to_string();
    let available_ut3_meshes: Vec<String> = pkg
        .exports
        .iter()
        .filter(|e| export_class_name(&pkg, e).eq_ignore_ascii_case("SkeletalMesh"))
        .map(|e| e.object_name.clone())
        .collect();
    if let Some(head) = head_name {
        if !available_ut3_meshes
            .iter()
            .any(|n| n.eq_ignore_ascii_case(head))
        {
            return Err(ParseError::MissingExport { name: head.into() });
        }
    }
    let chosen_mesh: Option<String> = if let Some(m) = mesh_name {
        Some(m.to_string())
    } else if !available_ut3_meshes.is_empty() {
        let picked = pick_default_ut3_body_mesh(&available_ut3_meshes);
        if picked.is_none() {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!(
                    "{} only contains modular UT3 body-part meshes (e.g. {}), not a single full-body character mesh; pass --asset <Mesh> (with --head <Head>), use a full-body package such as CH_*_Cine.upk, or assemble parts with `unrealizer mix`",
                    source_path.display(),
                    available_ut3_meshes
                        .iter()
                        .take(4)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            });
        }
        picked
    } else {
        None
    };
    let source = CharacterSource::Ue3Package {
        path: source_path.display().to_string(),
        package_name: pkg_stem.clone(),
        object_name: chosen_mesh.clone(),
    };
    let mut closure = load_ue3_closure(source, &pkg, &data, chosen_mesh.as_deref())?;
    let mut notes = Vec::new();
    if let Some(head) = head_name {
        let head_source = CharacterSource::Ue3Package {
            path: source_path.display().to_string(),
            package_name: pkg_stem,
            object_name: Some(head.to_string()),
        };
        let head_closure = load_ue3_closure(head_source, &pkg, &data, Some(head))?;
        let added = merge_head_closure_into_body(&mut closure, &head_closure);
        notes.push(format!(
            "merged UT3 head part `{head}` as skin slot 1 ({added} head-only bone(s))"
        ));
    }

    // Resolve any missing UT3 diffuse textures (e.g. `CH_Krall_Cine.upk`
    // importing body textures stored in sibling `CH_Krall_Male.upk`) from
    // extra `.upk` paths and same-prefix sibling `.upk` files.
    let missing_slots: Vec<usize> = closure
        .textures
        .iter()
        .enumerate()
        .filter_map(|(i, t)| t.is_none().then_some(i))
        .collect();
    if !missing_slots.is_empty() {
        let mut preferred_outer: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for &slot_i in &missing_slots {
            let mut cur = closure
                .character
                .mesh
                .materials
                .get(slot_i)
                .map_or(crate::package::ObjectRef::Null, |m| {
                    crate::package::ObjectRef::from_raw(m.texture_ref)
                });
            for _ in 0..16 {
                let crate::package::ObjectRef::Import(idx) = cur else {
                    break;
                };
                let Some(imp) = pkg.imports.get(idx as usize) else {
                    break;
                };
                if imp.outer.is_null() {
                    preferred_outer.insert(imp.object_name.to_ascii_lowercase());
                    break;
                }
                cur = imp.outer;
            }
        }
        let mut tex_pkg_paths: Vec<std::path::PathBuf> = extra_paths.to_vec();
        if let Some(parent) = source_path.parent() {
            // Prefix like "ch_krall" from "CH_Krall_Cine".
            let stem_low = source_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let parts: Vec<&str> = stem_low.split('_').collect();
            let prefix = if parts.len() >= 2 {
                format!("{}_{}", parts[0], parts[1])
            } else {
                stem_low.clone()
            };
            let mut same_prefix = Vec::new();
            let mut imported_pkgs = Vec::new();
            let mut other_ch = Vec::new();
            let parent = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            if let Ok(entries) = std::fs::read_dir(parent) {
                for ent in entries.flatten() {
                    let p = ent.path();
                    if p.file_name() == source_path.file_name()
                        || !p.is_file()
                        || tex_pkg_paths.contains(&p)
                    {
                        continue;
                    }
                    let ext_ok = p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                        e.eq_ignore_ascii_case("upk") || e.eq_ignore_ascii_case("xxx")
                    });
                    let Some(sl) = p
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(str::to_ascii_lowercase)
                    else {
                        continue;
                    };
                    if !ext_ok || sl.contains("_anim") || sl.ends_with("_sf") {
                        continue;
                    }
                    if !prefix.is_empty() && sl.starts_with(&prefix) {
                        same_prefix.push(p);
                    } else if preferred_outer.contains(&sl) {
                        imported_pkgs.push(p);
                    } else if sl.starts_with("ch_") {
                        // e.g. CH_TwinSouls_Cine textures live in CH_RTeam_*.
                        other_ch.push(p);
                    }
                }
            }
            // Keep extra_paths first in user order; same-prefix siblings and
            // explicitly imported outer packages next, then other CH_* files.
            same_prefix.sort();
            imported_pkgs.sort();
            other_ch.sort();
            tex_pkg_paths.extend(same_prefix);
            tex_pkg_paths.extend(imported_pkgs);
            tex_pkg_paths.extend(other_ch);
        }
        let mut resolved_ext_tex = 0usize;
        // Diffuse texture name of a material (by object ref) inside a package.
        let diffuse_name = |p: &Package, d: &[u8], mat_ref: i32| -> Option<String> {
            ue3::material::read_material_info(p, d, mat_ref)
                .and_then(|m| m.diffuse_ref.or(m.emissive_ref))
                .or_else(|| ue3::material::diffuse_texture(p, d, mat_ref))
                .map(|r| {
                    crate::assets::common::object_name(p, crate::package::ObjectRef::from_raw(r))
                })
        };
        // Per missing slot: imported material name and (once known) diffuse name.
        let mat_names: Vec<String> = missing_slots
            .iter()
            .map(|&slot_i| {
                let mat_ref = closure
                    .character
                    .mesh
                    .materials
                    .get(slot_i)
                    .map(|m| m.texture_ref)
                    .unwrap_or(0);
                crate::assets::common::object_name(
                    &pkg,
                    crate::package::ObjectRef::from_raw(mat_ref),
                )
            })
            .collect();
        let mut slot_diff_names: Vec<Option<String>> = missing_slots
            .iter()
            .map(|&slot_i| {
                let mat_ref = closure
                    .character
                    .mesh
                    .materials
                    .get(slot_i)
                    .map(|m| m.texture_ref)
                    .unwrap_or(0);
                diffuse_name(&pkg, &data, mat_ref)
            })
            .collect();
        let mut learned_at: Vec<Option<usize>> = slot_diff_names
            .iter()
            .map(|d| d.as_ref().map(|_| 0))
            .collect();
        let open_ue3 = |tp: &Path| -> Option<(Package, Vec<u8>)> {
            let raw = std::fs::read(tp).ok()?;
            let edata = Package::decompress_if_compressed(raw).ok()?;
            let epkg = Package::parse(&edata).ok()?;
            (epkg.header.generation == EngineGeneration::Ue3).then_some((epkg, edata))
        };
        for (pkg_idx, tp) in tex_pkg_paths.iter().enumerate() {
            if closure.textures.iter().all(Option::is_some) {
                break;
            }
            let Some((epkg, edata)) = open_ue3(tp) else {
                continue;
            };
            for (idx, &slot_i) in missing_slots.iter().enumerate() {
                if closure.textures[slot_i].is_some() {
                    continue;
                }
                // Look up the Material / MIC export in this sibling package to
                // learn the diffuse texture name and material flags, skipping
                // non-material exports that happen to share the name.
                if slot_diff_names[idx].is_none() {
                    if let Some((dn, info)) =
                        epkg.exports.iter().enumerate().find_map(|(exp_idx, e)| {
                            if !e.object_name.eq_ignore_ascii_case(&mat_names[idx]) {
                                return None;
                            }
                            let cls = crate::assets::common::export_class_name(&epkg, e);
                            if !matches!(
                                cls.as_str(),
                                "Material"
                                    | "MaterialInstanceConstant"
                                    | "MaterialInstanceTimeVarying"
                                    | "MaterialInstance"
                            ) {
                                return None;
                            }
                            let exp_ref = exp_idx as i32 + 1;
                            let info = ue3::material::read_material_info(&epkg, &edata, exp_ref);
                            let dn = diffuse_name(&epkg, &edata, exp_ref)?;
                            Some((dn, info))
                        })
                    {
                        if let (Some(info), Some(mat)) = (
                            info,
                            closure.materials.get_mut(slot_i).and_then(Option::as_mut),
                        ) {
                            mat.two_sided = info.two_sided;
                            mat.blend_mode = info.blend_mode;
                            mat.opacity_mask =
                                matches!(info.blend_mode, crate::ir::material::BlendMode::Masked);
                            mat.alpha_cutoff = info.alpha_cutoff;
                        }
                        slot_diff_names[idx] = Some(dn);
                        learned_at[idx] = Some(pkg_idx);
                    }
                }
                let Some(dn) = slot_diff_names[idx].as_deref() else {
                    continue;
                };
                let found_tex = pkg
                    .texture_by_name(dn, &data)
                    .ok()
                    .or_else(|| epkg.texture_by_name(dn, &edata).ok());
                if let Some(tex) = found_tex {
                    closure.textures[slot_i] = Some(tex);
                    resolved_ext_tex += 1;
                }
            }
        }
        // Second sweep: only needed if a name was learned after `pkg_idx == 0`,
        // and only over packages earlier than where that name was discovered.
        let remaining: Vec<(usize, usize)> = missing_slots
            .iter()
            .enumerate()
            .filter_map(|(idx, &slot_i)| {
                let &Some(at) = learned_at.get(idx)? else {
                    return None;
                };
                (closure.textures[slot_i].is_none() && slot_diff_names[idx].is_some() && at > 0)
                    .then_some((idx, at))
            })
            .collect();
        let max_scan = remaining.iter().map(|&(_, at)| at).max().unwrap_or(0);
        if max_scan > 0 {
            for (pkg_idx, tp) in tex_pkg_paths.iter().take(max_scan).enumerate() {
                if remaining
                    .iter()
                    .all(|&(idx, _)| closure.textures[missing_slots[idx]].is_some())
                {
                    break;
                }
                let Some((epkg, edata)) = open_ue3(tp) else {
                    continue;
                };
                for &(idx, at) in &remaining {
                    let slot_i = missing_slots[idx];
                    if pkg_idx >= at || closure.textures[slot_i].is_some() {
                        continue;
                    }
                    let Some(dn) = slot_diff_names[idx].as_deref() else {
                        continue;
                    };
                    if let Ok(tex) = epkg.texture_by_name(dn, &edata) {
                        closure.textures[slot_i] = Some(tex);
                        resolved_ext_tex += 1;
                    }
                }
            }
        }
        // Fallback sweep for UT3 `Texture2DComposite` crowd/FaceFX textures
        // (`SK_CH_Krall_Crowd_01_BODY_D01`, `MI_Bishop_FaceFx`, etc.) whose
        // runtime composite stubs carry zero cooked mips: map to the matching
        // pre-baked neutral `T_CH_<Family>_M(Body|Head)<NN>_D01_*` export.
        let still_missing: Vec<(usize, Vec<String>)> = missing_slots
            .iter()
            .enumerate()
            .filter_map(|(idx, &slot_i)| {
                if closure.textures[slot_i].is_some() {
                    return None;
                }
                let hint = format!(
                    "{} {}",
                    closure.character.name,
                    source_path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                );
                let prefs = ut3_composite_fallback_prefixes(
                    slot_diff_names[idx].as_deref(),
                    &mat_names[idx],
                    Some(&hint),
                );
                (!prefs.is_empty()).then_some((slot_i, prefs))
            })
            .collect();
        if !still_missing.is_empty() {
            let mut unresolved: Vec<usize> = (0..still_missing.len()).collect();
            for tp in std::iter::once(source_path)
                .chain(tex_pkg_paths.iter().map(std::path::PathBuf::as_path))
            {
                if unresolved.is_empty() {
                    break;
                }
                let Some((epkg, edata)) = open_ue3(tp) else {
                    continue;
                };
                let mut next_unresolved = Vec::new();
                for &ri in &unresolved {
                    let (slot_i, ref prefixes) = still_missing[ri];
                    let matched_name = prefixes.iter().find_map(|pref| {
                        epkg.exports.iter().find_map(|e| {
                            if !crate::assets::common::export_class_name(&epkg, e)
                                .eq_ignore_ascii_case("Texture2D")
                            {
                                return None;
                            }
                            let low = e.object_name.to_ascii_lowercase();
                            (low.starts_with(pref)
                                && !low.contains("_vred")
                                && !low.contains("_vblue")
                                && !low.contains("_vgreen"))
                            .then(|| e.object_name.clone())
                        })
                    });
                    if let Some(name) = matched_name {
                        if let Ok(tex) = epkg.texture_by_name(&name, &edata) {
                            closure.textures[slot_i] = Some(tex);
                            resolved_ext_tex += 1;
                            continue;
                        }
                    }
                    next_unresolved.push(ri);
                }
                unresolved = next_unresolved;
            }
        }
        // Last resort for un-authored `<none>` mesh slots (e.g. an 8-tri neck
        // helper slot on `SK_CH_TwinSouls_Cine_MaleB`): inherit a resolved body
        // texture from another slot so no flat white triangles remain.
        for (idx, &slot_i) in missing_slots.iter().enumerate() {
            if closure.textures[slot_i].is_none() && mat_names[idx].eq_ignore_ascii_case("<none>") {
                if let Some(fallback) = closure
                    .textures
                    .iter()
                    .flatten()
                    .rfind(|t| !t.name.to_ascii_lowercase().contains("eye"))
                    .cloned()
                {
                    closure.textures[slot_i] = Some(fallback);
                    resolved_ext_tex += 1;
                }
            }
        }
        if resolved_ext_tex > 0 {
            notes.push(format!(
                "resolved {resolved_ext_tex} external UT3 diffuse texture(s) from sibling package(s)"
            ));
        }
    }

    // Load animations from external UT3 AnimSet packages (e.g. CH_AnimHuman.upk,
    // CH_AnimKrall.upk, CH_AnimCorrupt.upk) passed via --anim-pkg / --skins.
    let mut existing_names: HashSet<String> = closure
        .character
        .animations
        .iter()
        .map(|a| a.name.to_ascii_lowercase())
        .collect();
    let mut external_loaded = 0usize;
    for extra in extra_paths {
        let eraw = match std::fs::read(extra) {
            Ok(b) => b,
            Err(e) => {
                notes.push(format!(
                    "skipped external UT3 file {}: {e}",
                    extra.display()
                ));
                continue;
            }
        };
        let edata = match Package::decompress_if_compressed(eraw) {
            Ok(b) => b,
            Err(e) => {
                notes.push(format!(
                    "skipped external UT3 file {}: {e}",
                    extra.display()
                ));
                continue;
            }
        };
        let epkg = match Package::parse(&edata) {
            Ok(p) => p,
            Err(e) => {
                notes.push(format!(
                    "skipped external UT3 package {}: {e}",
                    extra.display()
                ));
                continue;
            }
        };
        if epkg.header.generation != EngineGeneration::Ue3 {
            continue;
        }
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
                    let key = s.name.to_ascii_lowercase();
                    if existing_names.insert(key) {
                        closure.character.animations.push(s);
                        external_loaded += 1;
                    }
                }
            }
        }
    }
    if external_loaded > 0 {
        notes.push(format!(
            "merged {external_loaded} sequence(s) from external UT3 AnimSet package(s)"
        ));
    }

    // Alias UT3 gameplay clip names onto UT2004 core xPawn slots.
    let aliased = alias_ut3_ut2004_slots(&mut closure.character.animations);
    if aliased > 0 {
        notes.push(format!(
            "mapped {aliased} UT2004 core animation slot(s) from UT3 sequences"
        ));
    }

    // Append UT2004 alias leaf bones cleanly onto the UT3 skeleton.
    let added_aliases = append_ut2004_alias_bones(&mut closure.character);
    if added_aliases > 0 {
        notes.push(format!(
            "appended {added_aliases} UT2004 alias leaf bone(s) onto UT3 skeleton (preserving original UT3 weights)"
        ));
    }

    // Ensure unkeyed PhysX cloth/hair bones carry their exact bind translation
    // on every sequence instead of collapsing to (0,0,0) in UE2 ActorX import.
    let cloth_tracks = initialize_unkeyed_ut3_cloth_bones(&mut closure.character);
    if cloth_tracks > 0 {
        notes.push(format!(
            "initialized {cloth_tracks} unkeyed UT3 cloth/hair bone track(s) to bind translation"
        ));
    }

    Ok(PortSourceBundle {
        game: SourceGame::Ut3,
        closure,
        attach_tags: Vec::new(),
        stock_anim_link: None,
        notes,
    })
}

/// Alias UT3 gameplay `AnimSequence` names onto UT2004 core `xPawn` slots
/// (matching the verified `UT3HumanAnims` / `UT3KrallAnims` parity maps).
fn alias_ut3_ut2004_slots(anims: &mut Vec<crate::ir::IrAnimSequence>) -> usize {
    const UT3_SLOTS: &[(&str, &[&str])] = &[
        (
            "Idle_Rest",
            &[
                "Idle_Ready_Rif",
                "Idle_Ready_Sti",
                "Idle_Ready_Pis",
                "Idle_Ready",
            ],
        ),
        (
            "Idle_Rifle",
            &["Idle_Ready_Rif", "Idle_Ready_Sti", "Idle_Ready"],
        ),
        (
            "Idle_Biggun",
            &[
                "Idle_Ready_Sti",
                "Idle_Ready_Red",
                "Idle_Ready_Rif",
                "Idle_Ready",
            ],
        ),
        (
            "Idle_Character01",
            &[
                "CC_Human_Male_Idle",
                "CC_Krall_Male_Idle",
                "CC_Human_Female_Idle",
                "Idle_Ready_Rif",
            ],
        ),
        ("idle_chat", &["Idle_Ready_Pis", "Idle_Ready_Rif"]),
        ("Rifle_Aimed", &["Idle_Ready_Rif"]),
        ("Rifle_Burst", &["Idle_Ready_Rif"]),
        ("Biggun_Aimed", &["Idle_Ready_Sti", "Idle_Ready_Rif"]),
        ("Biggun_Burst", &["Idle_Ready_Sti", "Idle_Ready_Rif"]),
        ("RunF", &["Run_Fwd_Rif", "Run_Fwd_Sti", "Run_Fwd"]),
        ("RunB", &["Run_Bwd_Rif", "Run_Bwd_Sti", "Run_Bwd"]),
        ("RunL", &["Run_Lt_Rif", "Run_Lt_Sti", "Run_Lt"]),
        ("RunR", &["Run_Rt_Rif", "Run_Rt_Sti", "Run_Rt"]),
        ("WalkF", &["Walk_Fwd_Rif", "Run_Fwd_Rif"]),
        ("WalkB", &["Walk_Bwd_Rif", "Run_Bwd_Rif"]),
        ("WalkL", &["Walk_Lt_Rif", "Run_Lt_Rif"]),
        ("WalkR", &["Walk_Rt_Rif", "Run_Rt_Rif"]),
        (
            "Crouch",
            &[
                "Crouch_Idle_Ready_Rif",
                "Crouch_Idle_Rif",
                "Crouch_Idle_Sti",
                "Crouch_Idle",
            ],
        ),
        ("CrouchF", &["Crouch_Fwd_Rif", "Crouch_Fwd"]),
        ("CrouchB", &["Crouch_Bwd_Rif", "Crouch_Fwd_Rif"]),
        ("CrouchL", &["Crouch_Lt_Rif", "Crouch_Fwd_Rif"]),
        ("CrouchR", &["Crouch_Rt_Rif", "Crouch_Fwd_Rif"]),
        (
            "Jump_Takeoff",
            &["Jump_Idle_Up_Rif", "Jump_Start_Rif", "Jump_Start"],
        ),
        (
            "Jump_Mid",
            &["Jump_Idle_Down_Rif", "Jump_Mid_Rif", "Jump_Apex_Rif"],
        ),
        (
            "Jump_Land",
            &["Jump_Idle_Land_Rif", "Jump_Land_Rif", "Jump_Land"],
        ),
        (
            "DodgeF",
            &["Dbl_Jump_Idle_Up_Rif", "Jump_Idle_Up_Rif", "Dodge_Fwd_Rif"],
        ),
        (
            "DodgeB",
            &["Dbl_Jump_Idle_Up_Rif", "Jump_Idle_Up_Rif", "Dodge_Bwd_Rif"],
        ),
        (
            "DodgeL",
            &[
                "Dbl_Jump_Idle_Up_Rif",
                "Jump_Idle_Up_Rif",
                "Dodge_Lt_Rif",
                "Run_Lt_Rif",
            ],
        ),
        (
            "DodgeR",
            &[
                "Dbl_Jump_Idle_Up_Rif",
                "Jump_Idle_Up_Rif",
                "Dodge_Rt_Rif",
                "Run_Rt_Rif",
            ],
        ),
        ("DoubleJumpF", &["Dbl_Jump_Idle_Up_Rif", "Jump_Idle_Up_Rif"]),
        ("DoubleJumpB", &["Dbl_Jump_Idle_Up_Rif", "Jump_Idle_Up_Rif"]),
        ("DoubleJumpL", &["Dbl_Jump_Idle_Up_Rif", "Jump_Idle_Up_Rif"]),
        ("DoubleJumpR", &["Dbl_Jump_Idle_Up_Rif", "Jump_Idle_Up_Rif"]),
        ("WallDodgeF", &["Jump_Idle_Up_Rif", "Dbl_Jump_Idle_Up_Rif"]),
        ("WallDodgeB", &["Jump_Idle_Up_Rif", "Dbl_Jump_Idle_Up_Rif"]),
        ("WallDodgeL", &["Jump_Idle_Up_Rif", "Dbl_Jump_Idle_Up_Rif"]),
        ("WallDodgeR", &["Jump_Idle_Up_Rif", "Dbl_Jump_Idle_Up_Rif"]),
        ("TurnL", &["Run_Lt_Rif"]),
        ("TurnR", &["Run_Rt_Rif"]),
        ("Swim_Tread", &["Swim_Idle_Rif", "Idle_Ready_Rif"]),
        ("SwimF", &["Swim_Fwd_Rif", "Run_Fwd_Rif"]),
        ("SwimB", &["Swim_Bwd_Rif", "Run_Bwd_Rif"]),
        ("SwimL", &["Swim_Lt_Rif", "Run_Lt_Rif"]),
        ("SwimR", &["Swim_Rt_Rif", "Run_Rt_Rif"]),
        ("Weapon_Switch", &["Weap_Switch_Rif", "Idle_Ready_Rif"]),
    ];

    let existing: HashSet<String> = anims.iter().map(|a| a.name.to_ascii_lowercase()).collect();
    let mut to_add = Vec::new();
    for &(slot, pats) in UT3_SLOTS {
        if existing.contains(&slot.to_ascii_lowercase()) {
            continue;
        }
        let found = pats
            .iter()
            .find_map(|p| anims.iter().find(|a| a.name.eq_ignore_ascii_case(p)));
        if let Some(src) = found {
            let mut seq = src.clone();
            seq.name = slot.to_string();
            to_add.push(seq);
        }
    }
    let added = to_add.len();
    anims.extend(to_add);
    added
}

fn append_ut2004_alias_bones(character: &mut crate::ir::IrCharacter) -> usize {
    let mut added = 0usize;
    for &(alias, parents) in UT3_TO_UT2004_ALIAS_BONES {
        if character
            .skeleton
            .bones
            .iter()
            .any(|b| b.name.eq_ignore_ascii_case(alias))
        {
            continue;
        }
        let parent_idx = parents.iter().find_map(|p| {
            character
                .skeleton
                .bones
                .iter()
                .position(|b| b.name.eq_ignore_ascii_case(p))
        });
        if let Some(p_idx) = parent_idx {
            character.skeleton.bones.push(IrBone {
                name: alias.into(),
                parent: p_idx as i32,
                bind_translation: [0.0; 3],
                bind_rotation: Q_IDENTITY,
                bind_scale: [1.0; 3],
            });
            added += 1;
        }
    }
    if added > 0 {
        character.sync_mesh_skeleton();
    }
    added
}

fn initialize_unkeyed_ut3_cloth_bones(character: &mut crate::ir::IrCharacter) -> usize {
    let cloth_bones: Vec<(usize, [f32; 3], [f32; 4])> = character
        .skeleton
        .bones
        .iter()
        .enumerate()
        .filter(|(_, b)| {
            let n = b.name.to_ascii_lowercase();
            n.contains("cloth") || n.contains("hair") || n.contains("flap") || n.contains("skirt")
        })
        .map(|(i, b)| (i, b.bind_translation, b.bind_rotation))
        .collect();
    if cloth_bones.is_empty() {
        return 0;
    }

    let mut added = 0usize;
    for seq in &mut character.animations {
        let keyed: HashSet<usize> = seq.tracks.iter().map(|t| t.bone).collect();
        let frames = seq.num_frames.max(1) as usize;
        let rate = seq.rate.max(0.001);
        for &(b_idx, bind_t, bind_q) in &cloth_bones {
            if keyed.contains(&b_idx) {
                continue;
            }
            let times = (0..frames).map(|f| f as f32 / rate).collect();
            seq.tracks.push(IrBoneTrack {
                bone: b_idx,
                times,
                translations: vec![bind_t; frames],
                rotations: vec![bind_q; frames],
                scales: Vec::new(),
            });
            added += 1;
        }
    }
    added
}

/// Auto-detect and load any supported source character (UT99/UE1, UC1, UC2,
/// Unreal II `.gem`, or UT3 `.upk`/`.xxx`) into a normalized [`PortSourceBundle`].
pub fn load_port_source(
    source_path: &Path,
    package_in_umod: Option<&str>,
    body_mesh: Option<&str>,
    head_mesh: Option<&str>,
    no_auto_head: bool,
    extra_paths: &[std::path::PathBuf],
    ut2004_root: Option<&Path>,
) -> Result<PortSourceBundle> {
    let ext = source_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "gem" {
        return load_unreal2_source(source_path, body_mesh, extra_paths);
    }
    if ext == "upk" || ext == "xxx" {
        return load_ut3_source_with_head(source_path, body_mesh, head_mesh, extra_paths);
    }
    if ext == "umd" || ext == "umod" {
        return load_uc1_source(source_path, package_in_umod, body_mesh, extra_paths);
    }
    let bytes = std::fs::read(source_path)?;
    let data = Package::decompress_if_compressed(bytes)?;
    let pkg = Package::parse(&data)?;
    if pkg.header.generation == EngineGeneration::Ue1 {
        return load_ut99_source(source_path, body_mesh, extra_paths, ut2004_root);
    }
    if pkg.header.generation == EngineGeneration::Ue3 {
        return load_ut3_source_with_head(source_path, body_mesh, head_mesh, extra_paths);
    }
    match detect_ue2_source_game(&pkg) {
        SourceGame::Uc2 => {
            load_uc2_source(source_path, body_mesh, head_mesh, no_auto_head, extra_paths)
        }
        SourceGame::Uc1 => load_uc1_source(source_path, package_in_umod, body_mesh, extra_paths),
        // Any other UE2 character package (U2XMP, a UT2004 mod) reads the
        // same way but is not UC1.
        SourceGame::Ue2Generic => {
            let mut bundle = load_uc1_source(source_path, package_in_umod, body_mesh, extra_paths)?;
            bundle.game = SourceGame::Ue2Generic;
            Ok(bundle)
        }
        SourceGame::Ut99 => load_ut99_source(source_path, body_mesh, extra_paths, ut2004_root),
        SourceGame::Unreal2 => load_unreal2_source(source_path, body_mesh, extra_paths),
        SourceGame::Ut3 => {
            load_ut3_source_with_head(source_path, body_mesh, head_mesh, extra_paths)
        }
    }
}

/// Load any UE2 character package automatically dispatching UC1 vs UC2 vs generic UE2.
pub fn load_ue2_port_source(
    source_path: &Path,
    package_in_umod: Option<&str>,
    body_mesh: Option<&str>,
    head_mesh: Option<&str>,
    no_auto_head: bool,
    extra_skin_paths: &[std::path::PathBuf],
) -> Result<PortSourceBundle> {
    let ext = source_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "umd" || ext == "umod" {
        return load_uc1_source(source_path, package_in_umod, body_mesh, extra_skin_paths);
    }
    let bytes = std::fs::read(source_path)?;
    let pkg = Package::parse(&bytes)?;
    match detect_ue2_source_game(&pkg) {
        SourceGame::Uc2 => load_uc2_source(
            source_path,
            body_mesh,
            head_mesh,
            no_auto_head,
            extra_skin_paths,
        ),
        SourceGame::Ut99
        | SourceGame::Uc1
        | SourceGame::Ue2Generic
        | SourceGame::Unreal2
        | SourceGame::Ut3 => {
            load_uc1_source(source_path, package_in_umod, body_mesh, extra_skin_paths)
        }
    }
}

/// Reverse every triangle's winding (swap its last two corners).
fn flip_winding(indices: &mut [u32]) {
    for t in indices.as_chunks_mut::<3>().0 {
        t.swap(1, 2);
    }
}

/// Map UT3 `Texture2DComposite` crowd or FaceFX diffuse/material names onto
/// ordered lowercase neutral `Texture2D` prefixes to search in sibling packages.
fn ut3_composite_fallback_prefixes(
    diff_name: Option<&str>,
    mat_name: &str,
    char_hint: Option<&str>,
) -> Vec<String> {
    let ml = mat_name.to_ascii_lowercase();
    if ml == "mi_bishop_facefx" {
        return vec![
            "t_ch_rteam_mhead04_d01_v01".into(),
            "t_ch_rteam_mhead04_d01".into(),
            "t_ch_rteam_mhead02_d01_v01".into(),
            "t_ch_rteam_mhead01_d01_v01".into(),
        ];
    }
    let ch = char_hint.unwrap_or("").to_ascii_lowercase();
    if ml == "<none>"
        && (ch.contains("twinsoul") || ch.contains("twinsould") || ch.contains("rteam"))
    {
        return vec![
            "t_ch_mneckstump_d01_v01".into(),
            "t_ch_rteam_mbody02_d01_v01".into(),
        ];
    }
    let dl = diff_name.unwrap_or("").to_ascii_lowercase();
    let probe = if !dl.is_empty() { &dl } else { &ml };
    if !probe.contains("crowd") && !probe.contains("_d0") {
        return Vec::new();
    }
    let fams: &[&str] = if probe.contains("krall") {
        &["krall"]
    } else if probe.contains("twinsoul") || probe.contains("twinsould") {
        &["rteam", "twinsouls"]
    } else if probe.contains("irong") {
        &["irong", "ironguard"]
    } else if probe.contains("necris") {
        &["necris"]
    } else if probe.contains("liandri") {
        &["liandri"]
    } else if probe.contains("corrupt") {
        &["corrupt"]
    } else {
        return Vec::new();
    };
    let part = if probe.contains("_head") {
        "mhead"
    } else if probe.contains("_body") {
        "mbody"
    } else {
        return Vec::new();
    };
    let variant = probe
        .split('_')
        .find(|tok| tok.len() == 2 && tok.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or("01");
    let mut vars = vec![variant];
    if variant != "01" {
        vars.push("01");
    }
    let mut out = Vec::new();
    for v in vars {
        for fam in fams {
            out.push(format!("t_ch_{fam}_{part}{v}_d01_v01"));
            out.push(format!("t_ch_{fam}_{part}{v}_d01"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::IrCharacter;
    use crate::ut2004_port::pose::Q_IDENTITY;

    #[test]
    fn auto_ut3_honors_the_requested_head() {
        let dir = super::super::test_dir("ut3-head");
        for name in ["Body.upk", "Body.xxx", "Body.u"] {
            let file = dir.join(name);
            std::fs::write(
                &file,
                crate::package::fixtures::minimal_ue3_package(500, "SkeletalMesh", "Body"),
            )
            .unwrap();
            let result = load_port_source(
                &file,
                None,
                Some("Body"),
                Some("MissingHead"),
                false,
                &[],
                None,
            );
            assert!(
                matches!(result, Err(ParseError::MissingExport { name }) if name == "MissingHead")
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn default_body_uses_its_resolved_head() {
        let names = b"GemBlueprint\0Body\0HeadA\0HeadB\0AttachBlueprint\0AttachNode\0Merc Head\0";
        let mut words = vec![0u32; 88];
        words[0] = u32::from_le_bytes(*b"LGEM");
        words[3..8].copy_from_slice(&[names.len() as u32, 7, 352, 3, 128]);
        words[12..14].copy_from_slice(&[2, 320]);
        words[32] = 1;
        words[40] = 2;
        words[48] = 2;
        words[64] = 3;
        words[80..88].copy_from_slice(&[4, 3, 4, 0, 5, 6, 3, 0]);
        let mut bytes: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        bytes.extend_from_slice(names);
        for requested in [None, Some("Body")] {
            assert_eq!(
                u2_attached_head(&bytes, requested, "Body", None).as_deref(),
                Some("HeadB")
            );
        }
    }

    #[test]
    fn slowed_uc2_aliases_keep_the_notify_frame() {
        let mut clips = ["Run_Fwd_Rif", "Crouch_Run_Fwd_Rif"]
            .map(|name| crate::ir::IrAnimSequence {
                name: name.into(),
                rate: 20.,
                num_frames: 20,
                curves: vec![],
                tracks: vec![],
                notifies: vec![crate::ir::IrAnimNotify {
                    time: 0.5,
                    function: "PlayFootStepLeft".into(),
                }],
            })
            .to_vec();
        alias_uc2_ut2004_slots(&mut clips);
        for slot in ["RunF", "WalkF", "CrouchF"] {
            let seq = clips.iter().find(|s| s.name == slot).unwrap();
            assert!((seq.notifies[0].time * seq.rate - 10.).abs() < 1e-5);
        }
    }

    #[test]
    fn crouch_slots_have_no_standing_or_running_fallbacks() {
        let mut seen = 0;
        for (slot, _, cands) in UC2_TO_UT2004_SLOTS {
            if slot.starts_with("Crouch") {
                seen += 1;
                assert!(!cands.is_empty(), "{slot} has no candidates");
                for c in *cands {
                    assert!(
                        !c.starts_with("Idle_") && !c.starts_with("Run_"),
                        "{slot} has standing fallback {c}"
                    );
                }
            }
        }
        assert_eq!(seen, 5);
    }

    #[test]
    fn flip_winding_reverses_each_triangle() {
        let mut idx = vec![0, 1, 2, 3, 4, 5];
        flip_winding(&mut idx);
        assert_eq!(idx, vec![0, 2, 1, 3, 5, 4]);
    }

    #[test]
    fn golem_rename_takes_the_prefix_from_the_root_bone() {
        for root in ["Merc", "MercHeavy", "Skaarj"] {
            let mut ch = IrCharacter::new("Body");
            let parts = [
                "", " Pelvis", " Spine", " Head", " L Thigh", " R Thigh", " R Hand",
            ];
            for (i, part) in parts.iter().enumerate() {
                ch.skeleton.bones.push(IrBone {
                    name: format!("{root}{part}"),
                    parent: i as i32 - 1,
                    bind_translation: [0.0; 3],
                    bind_rotation: Q_IDENTITY,
                    bind_scale: [1.0; 3],
                });
            }
            assert_eq!(rename_golem_merc_to_bip01(&mut ch), parts.len(), "{root}");
            let names: Vec<&str> = ch.skeleton.bones.iter().map(|b| b.name.as_str()).collect();
            assert_eq!(names[0], "Bip01");
            assert_eq!(names[2], "Bip01 Spine");
            assert_eq!(names[6], "Bip01 R Hand");
        }
    }

    #[test]
    fn u2_glass_slots_blend_without_turning_solid_skins_see_through() {
        let mut ch = IrCharacter::new("Body");
        // 0 visor (blended), 1 face (solid), 2 hair (blended, the face's
        // skin), 3 glow (blended, opaque skin), 4 blended but draws nothing.
        for (i, flags) in [PF_ALPHA_BLEND, 0, PF_ALPHA_BLEND, PF_ALPHA_BLEND]
            .into_iter()
            .enumerate()
        {
            ch.mesh.materials.push(IrMeshMaterial {
                poly_flags: flags,
                texture_ref: 0,
                skin_index: i as i32,
            });
            ch.mesh.sections.push(IrMeshSection {
                material_index: i as i32,
                first_index: i as u32 * 3,
                index_count: 3,
            });
        }
        ch.mesh.materials.push(IrMeshMaterial {
            poly_flags: PF_ALPHA_BLEND,
            texture_ref: 0,
            skin_index: 4,
        });
        let tex = |name: &str, alpha: u8| {
            let mut t = crate::ir::IrTexture::new(name);
            t.push_mip(crate::ir::IrTextureMip::new(1, 1, vec![9, 9, 9, alpha]).unwrap())
                .unwrap();
            Some(t)
        };
        let mut closure = CharacterClosure::new(
            CharacterSource::Ue2Package {
                path: "test".into(),
                package_name: "T".into(),
                object_name: None,
            },
            ch,
        );
        closure.textures = vec![
            tex("Visor", 80),
            tex("Head", 80),
            tex("Head", 80),
            tex("Glow", 255),
            tex("Unused", 80),
        ];
        let mut plasma = closure.clone();
        plasma.textures[4] = tex("HeadEnergy", 50);
        assert_eq!(
            blend_u2_glass_slots(&mut plasma),
            ["Visor", "HeadEnergy"],
            "a plasma slot takes its skin's energy copy"
        );
        assert_eq!(blend_u2_glass_slots(&mut closure), ["Visor", "HeadGlass"]);
        let got: Vec<(&str, bool)> = closure
            .textures
            .iter()
            .flatten()
            .map(|t| (t.name.as_str(), t.alpha_texture))
            .collect();
        assert_eq!(
            got,
            [
                ("Visor", true),
                ("Head", false),
                ("HeadGlass", true),
                ("Glow", false),
                ("Unused", false),
            ]
        );
    }

    #[test]
    fn merge_head_closure_maps_shared_bones_and_adds_head_only_bones() {
        let mut body_ch = IrCharacter::new("NF_Body");
        body_ch.skeleton.bones.push(IrBone {
            name: "Bip01".into(),
            parent: -1,
            bind_translation: [0.0; 3],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        body_ch.skeleton.bones.push(IrBone {
            name: "Head".into(),
            parent: 0,
            bind_translation: [0.0, 0.0, 70.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        body_ch.mesh.vertices.push(IrVertex {
            position: [0.0, 0.0, 40.0],
            normal: [0.0, 0.0, 1.0],
            uv: [0.0, 0.0],
            influences: vec![IrInfluence {
                bone: 0,
                weight: 1.0,
            }],
        });
        body_ch.mesh.materials.push(IrMeshMaterial {
            poly_flags: 0,
            texture_ref: 0,
            skin_index: 0,
        });
        body_ch.sync_mesh_skeleton();

        let mut head_ch = IrCharacter::new("NF_Head");
        head_ch.skeleton.bones.push(IrBone {
            name: "Head".into(),
            parent: -1,
            bind_translation: [0.0, 0.0, 70.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        head_ch.skeleton.bones.push(IrBone {
            name: "b_hair_01".into(),
            parent: 0,
            bind_translation: [0.0, -5.0, 75.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        head_ch.mesh.vertices.push(IrVertex {
            position: [0.0, 0.0, 80.0],
            normal: [0.0, 0.0, 1.0],
            uv: [0.5, 0.5],
            influences: vec![IrInfluence {
                bone: 1, // b_hair_01 -> should remap to index 2 in body!
                weight: 1.0,
            }],
        });
        head_ch.mesh.indices = vec![0, 0, 0];
        head_ch.sync_mesh_skeleton();

        let mut body = CharacterClosure::new(
            CharacterSource::Ue2Package {
                path: "test".into(),
                package_name: "K_Female".into(),
                object_name: Some("NF_Body".into()),
            },
            body_ch,
        );
        let head = CharacterClosure::new(
            CharacterSource::Ue2Package {
                path: "test".into(),
                package_name: "K_Female".into(),
                object_name: Some("NF_Head".into()),
            },
            head_ch,
        );

        let added = merge_head_closure_into_body(&mut body, &head);
        assert_eq!(added, 1);
        assert_eq!(body.character.skeleton.bones.len(), 3);
        assert_eq!(body.character.skeleton.bones[2].name, "b_hair_01");
        assert_eq!(body.character.skeleton.bones[2].parent, 1);
        assert_eq!(body.character.mesh.vertices[1].influences[0].bone, 2);
        assert_eq!(body.character.mesh.materials.len(), 2);
        assert_eq!(
            body.character.mesh.sections.last().unwrap().material_index,
            1
        );
    }

    #[test]
    fn golem_rename_normalizes_compact_biped_limbs_and_dummy_feet() {
        let mut ch = IrCharacter::new("Neban");
        let spec = [
            ("NeBan ROOT", -1),
            ("NeBan Pelvis", 0),
            ("NeBan Spine", 0),
            ("NeBan LClavicle", 2),
            ("NeBan LUpperArm", 3),
            ("NeBan LForeArm", 4),
            ("NeBan LHand", 5),
            ("NeBan LThigh", 1),
            ("NeBan LCalf", 7),
            ("Dummy LFoot", 8),
            ("NeBan RThigh", 1),
            ("NeBan RCalf", 10),
            ("Dummy RFoot", 11),
        ];
        for &(name, parent) in &spec {
            ch.skeleton.bones.push(IrBone {
                name: name.into(),
                parent,
                bind_translation: [0.0; 3],
                bind_rotation: Q_IDENTITY,
                bind_scale: [1.0; 3],
            });
        }
        let renamed = rename_golem_merc_to_bip01(&mut ch);
        assert!(renamed >= spec.len());
        let names: Vec<&str> = ch.skeleton.bones.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Bip01",
                "Bip01 Pelvis",
                "Bip01 Spine",
                "Bip01 L Clavicle",
                "Bip01 L UpperArm",
                "Bip01 L Forearm",
                "Bip01 L Hand",
                "Bip01 L Thigh",
                "Bip01 L Calf",
                "Bip01 L Foot",
                "Bip01 R Thigh",
                "Bip01 R Calf",
                "Bip01 R Foot",
            ]
        );
    }

    #[test]
    fn alias_unreal2_slots_prefers_standing_idles_and_avoids_ambiguous_substrings() {
        use crate::ir::IrAnimSequence;
        let seq_with = |name: &str, rate: f32| -> IrAnimSequence {
            let mut s = IrAnimSequence::new(name);
            s.rate = rate;
            s
        };

        // Hawkins: must pick SectorCommanderIdle01 (not Stance02Idle01),
        // and must NOT map WalkL onto SectorCommanderFastwalkLookBack01.
        let mut hawkins = vec![
            seq_with("SectorCommanderStance02Idle01", 30.0),
            seq_with("SectorCommanderIdle01", 31.0),
            seq_with("SectorCommanderFastwalkLookBack01", 32.0),
            seq_with("SectorCommanderSlowWalk", 33.0),
        ];
        alias_unreal2_ut2004_slots(&mut hawkins);
        let find_rate =
            |v: &[IrAnimSequence], slot: &str| v.iter().find(|a| a.name == slot).map(|a| a.rate);
        assert_eq!(find_rate(&hawkins, "Idle_Rest"), Some(31.0));
        assert_eq!(find_rate(&hawkins, "Idle_Rifle"), Some(31.0));
        assert_eq!(find_rate(&hawkins, "WalkF"), Some(33.0));
        assert_eq!(find_rate(&hawkins, "WalkL"), None);

        // Kai: standing IdleWait01 must win over KaiDuckIdle-DuckIdle01.
        let mut kai = vec![
            seq_with("KaiDuckIdle-DuckIdle01", 20.0),
            seq_with("KaiIdlewait-IdleWait01", 21.0),
        ];
        alias_unreal2_ut2004_slots(&mut kai);
        assert_eq!(find_rate(&kai, "Idle_Rest"), Some(21.0));
        assert_eq!(find_rate(&kai, "Crouch"), Some(20.0));

        // Tosc: standing ToscIdle01 must win over ToscIdleSetHurt01.
        let mut tosc = vec![
            seq_with("ToscIdleSetHurt01", 40.0),
            seq_with("ToscIdle01", 41.0),
        ];
        alias_unreal2_ut2004_slots(&mut tosc);
        assert_eq!(find_rate(&tosc, "Idle_Rest"), Some(41.0));

        // Neban: standing, walk forward, and turns map cleanly.
        let mut neban = vec![
            seq_with("nebanListen02_Front", 50.0),
            seq_with("nebanWalk04_Steady", 51.0),
            seq_with("nebanTurnLeft", 52.0),
            seq_with("nebanTurnRght", 53.0),
        ];
        alias_unreal2_ut2004_slots(&mut neban);
        assert_eq!(find_rate(&neban, "Idle_Rest"), Some(50.0));
        assert_eq!(find_rate(&neban, "WalkF"), Some(51.0));
        assert_eq!(find_rate(&neban, "TurnL"), Some(52.0));
        assert_eq!(find_rate(&neban, "TurnR"), Some(53.0));
    }

    #[test]
    fn pick_default_ut3_body_mesh_rejects_modular_part_only_packages() {
        let modular = vec![
            "SK_CH_IronG_Male_Arms01".to_string(),
            "SK_CH_IronG_Male_Boots02".to_string(),
            "SK_CH_IronG_Male_FaceMask01".to_string(),
            "SK_CH_IronG_Male_Goggle01".to_string(),
            "SK_CH_IronG_Male_HalfHelmet01".to_string(),
            "SK_CH_IronG_Male_Head01".to_string(),
            "SK_CH_Corrupt_Male_Headunit01".to_string(),
            "SK_CH_IronG_Male_LShoPad01".to_string(),
            "SK_CH_IronG_Male_NeckStump01".to_string(),
            "SK_CH_Krall_Male_KneePad01".to_string(),
            "SK_CH_IronG_Male_Torso01".to_string(),
        ];
        assert_eq!(pick_default_ut3_body_mesh(&modular), None);

        let mixed = vec![
            "SK_CH_IronG_Male_Arms01".to_string(),
            "SK_CH_IronG_Male_Goggle01".to_string(),
            "SK_CH_IronGuard_MaleA".to_string(),
            "SK_CH_Krall_Crowd_02".to_string(),
            "SK_CH_XanMk1_MasterMesh".to_string(),
        ];
        assert_eq!(
            pick_default_ut3_body_mesh(&mixed),
            Some("SK_CH_IronGuard_MaleA".to_string())
        );

        let master_first = vec![
            "SK_CH_XanMk1_MasterMesh".to_string(),
            "SK_CH_XanMk1_Arms01".to_string(),
        ];
        assert_eq!(
            pick_default_ut3_body_mesh(&master_first),
            Some("SK_CH_XanMk1_MasterMesh".to_string())
        );

        let torso_head = vec!["Custom_Head".to_string(), "Custom_Torso".to_string()];
        assert_eq!(
            pick_default_ut3_body_mesh(&torso_head),
            Some("Custom_Torso".to_string())
        );

        let prefix_word = vec!["SK_CH_Foot_Soldier".to_string(), "Armour_Full".to_string()];
        assert_eq!(
            pick_default_ut3_body_mesh(&prefix_word),
            Some("SK_CH_Foot_Soldier".to_string())
        );
    }

    #[test]
    fn uc2_foreign_child_translation_clamps_stretched_tracks_only() {
        let mut ch = IrCharacter::new("Bot");
        let bone = |name: &str, parent: i32, t: [f32; 3]| IrBone {
            name: name.into(),
            parent,
            bind_translation: t,
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        };
        ch.skeleton.bones = vec![
            bone("Bip01", -1, [0.0; 3]),
            bone("hips", 0, [0.0, 0.0, 45.0]),
            bone("spine1", 1, [0.0, 18.0, 0.0]),
            bone("hand", 2, [10.0, 0.0, 0.0]),
        ];
        ch.animations.push(crate::ir::IrAnimSequence {
            name: "Rifle_Aimed".into(),
            rate: 30.0,
            num_frames: 3,
            tracks: vec![
                IrBoneTrack {
                    bone: 1,
                    times: vec![0.0],
                    rotations: vec![Q_IDENTITY],
                    translations: vec![[0.0, 0.0, 30.0]],
                    scales: Vec::new(),
                },
                IrBoneTrack {
                    bone: 2,
                    times: vec![0.0, 1.0 / 30.0, 2.0 / 30.0],
                    rotations: vec![Q_IDENTITY; 3],
                    translations: vec![[0.0, 10.0, 0.0], [0.0, 18.0, 0.0], [0.0, -18.0, 0.0]],
                    scales: Vec::new(),
                },
                IrBoneTrack {
                    bone: 3,
                    times: vec![0.0],
                    rotations: vec![Q_IDENTITY],
                    translations: vec![[0.0, 10.0, 0.0]],
                    scales: Vec::new(),
                },
            ],
            notifies: vec![],
            curves: Vec::new(),
        });
        let locks = lock_uc2_foreign_child_translations(&mut ch);
        assert_eq!(locks.triggered_tracks, 1);
        assert_eq!(locks.outlier_samples, 1);
        assert_eq!(locks.changed_keys, 2);
        assert_eq!(locks.max_displacement, 36.0);
        assert_eq!(ch.animations[0].tracks[0].translations[0], [0.0, 0.0, 30.0]);
        assert_eq!(
            ch.animations[0].tracks[1].translations,
            [[0.0, 18.0, 0.0]; 3]
        );
        assert_eq!(ch.animations[0].tracks[2].translations[0], [0.0, 10.0, 0.0]);
    }

    #[test]
    fn uc2_translation_lock_uses_strict_length_thresholds() {
        let mut ch = IrCharacter::new("Bot");
        ch.skeleton.add_bone(IrBone::new("root", -1));
        let mut clip = crate::ir::IrAnimSequence::new("Idle");
        // 2 UU at length 10 is over 15%. 3 UU at length 20 is exactly 15%.
        for (name, bind, key) in [("hand", 10.0, 12.0), ("spine", 20.0, 23.0)] {
            let mut bone = IrBone::new(name, 0);
            bone.bind_translation = [bind, 0.0, 0.0];
            let mut track = IrBoneTrack::new(ch.skeleton.add_bone(bone));
            track.translations.push([key, 0.0, 0.0]);
            clip.tracks.push(track);
        }
        ch.animations.push(clip);
        let locks = lock_uc2_foreign_child_translations(&mut ch);
        assert_eq!(locks.triggered_tracks, 0);
        assert_eq!(locks.outlier_samples, 0);
        assert_eq!(locks.changed_keys, 0);
        assert_eq!(ch.animations[0].tracks[0].translations[0], [12.0, 0.0, 0.0]);
        assert_eq!(ch.animations[0].tracks[1].translations[0], [23.0, 0.0, 0.0]);
    }

    #[test]
    fn uc2_common_sequences_keep_specific_clips_and_first_common_match() {
        use crate::ir::IrAnimSequence;

        let mut specific = vec![IrAnimSequence::new("Walk")];
        let common = ["walk", "Idle", "idle"]
            .into_iter()
            .map(IrAnimSequence::new)
            .collect();
        assert_eq!(append_missing_uc2_sequences(&mut specific, common), 1);
        let names: Vec<_> = specific.iter().map(|clip| clip.name.as_str()).collect();
        assert_eq!(names, ["Walk", "Idle"]);
    }

    #[test]
    fn ut3_composite_fallback_maps_crowd_and_bishop_facefx() {
        let kc = ut3_composite_fallback_prefixes(
            Some("SK_CH_Krall_Crowd_02_BODY_D01"),
            "SK_CH_Krall_Crowd_02_BODY_MIC",
            Some("SK_CH_Krall_Crowd_02"),
        );
        assert_eq!(kc[0], "t_ch_krall_mbody02_d01_v01");
        assert!(kc.contains(&"t_ch_krall_mbody01_d01_v01".to_string()));

        let tc = ut3_composite_fallback_prefixes(
            Some("SK_CH_TwinSould_Crowd_02_HEAD_D01"),
            "SK_CH_TwinSould_Crowd_02_HEAD_MIC",
            Some("SK_CH_TwinSould_Crowd_02"),
        );
        assert_eq!(tc[0], "t_ch_rteam_mhead02_d01_v01");

        let bf = ut3_composite_fallback_prefixes(None, "MI_Bishop_FaceFx", Some("CH_TwinSouls"));
        assert_eq!(bf[0], "t_ch_rteam_mhead04_d01_v01");

        assert!(ut3_composite_fallback_prefixes(None, "<None>", Some("SK_CH_Krall")).is_empty());
        assert!(
            !ut3_composite_fallback_prefixes(None, "<None>", Some("CH_TwinSouls_Cine")).is_empty()
        );
    }
}
