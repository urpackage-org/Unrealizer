// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UT99 / UE1 character adapter for UT2004 (`SourceGame::Ut99`).
//!
//! Handles both UE1 character pipelines cleanly:
//! 1. **Skeletal UE1 characters** (e.g. UT99 Bonus Pack 4 `SkeletalChars.u`:
//!    `XanMk2`, `WarBoss`) — loaded with their native UE1 skeleton and
//!    animations, then aliased onto UT2004 core slots.
//! 2. **Vertex-animated UE1 characters** (`LodMesh` / `Mesh`, e.g. `Botpack.u`
//!    `Soldier`, `SGirl`, `Commando`, `Boss`, `TSkM`, `TNali`, or `UPak.u`
//!    `marine`) — extracts the cleanest upright standing frame, aligns the mesh
//!    mathematically onto a stock UT2004 donor skeleton (`HumanMaleA`,
//!    `HumanFemaleA`, `SkaarjAnims`, `Jugg`, or `Bot`), computes smooth
//!    anatomical bone-segment skin weights (up to 4 bones/vertex with
//!    left/right limb separation), and links the stock UT2004 animation set so
//!    the ported character gets 100% stock UT2004 animations, weapon sockets,
//!    vehicle seating, and Karma ragdoll support.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use crate::assets::common::export_class_name;
use crate::assets::ue2;
use crate::convert::character::{load_ue1_skeletal_closure, load_ue1_vertex_closure};
use crate::error::Result;
use crate::games::ut2004::AnimationLink;
use crate::ir::closure::CharacterSource;
use crate::ir::mesh::LegacyMeshPlacement;
use crate::ir::{IrAnimSequence, IrBone, IrBoneTrack, IrCharacter, IrInfluence, IrSkeleton};
use crate::package::Package;

use super::adapters::{PortSourceBundle, SourceGame};
use super::motion::qswing;
use super::pose::{
    add, bounds, dot, floor_z, len, normalize, qconj, qmul, qnorm, qrot, rotator_quat, scale, sub,
    Rig, Q, Q_IDENTITY, V3,
};

/// Load a UT99 / UE1 character (PS2 ActorX `.psk`+`.psa`, UE1 `SkeletalMesh`,
/// or PC `BotPack.u` vertex mesh) into a UT2004-ready [`PortSourceBundle`].
pub fn load_ut99_source(
    source_path: &Path,
    mesh_name: Option<&str>,
    extra_paths: &[PathBuf],
    ut2004_root: Option<&Path>,
) -> Result<PortSourceBundle> {
    if source_path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("psk"))
    {
        return load_ut99_ps2_psk_source(source_path, extra_paths);
    }

    let data = std::fs::read(source_path)?;
    let pkg = Package::parse(&data)?;

    let mut extra_bufs: Vec<Vec<u8>> = Vec::new();
    for p in extra_paths {
        if let Ok(b) = std::fs::read(p) {
            extra_bufs.push(b);
        }
    }
    let parsed_extras: Vec<(Package, &[u8])> = extra_bufs
        .iter()
        .filter_map(|b| Package::parse(b).ok().map(|p| (p, b.as_slice())))
        .collect();
    let extra_refs: Vec<(&Package, &[u8])> = parsed_extras.iter().map(|(p, b)| (p, *b)).collect();

    let mut search_dirs = Vec::new();
    if let Some(parent) = source_path.parent() {
        search_dirs.push(parent.to_path_buf());
        if let Some(grand) = parent.parent() {
            for sub in ["Textures", "System"] {
                let d = grand.join(sub);
                if d.is_dir() {
                    search_dirs.push(d);
                }
            }
        }
    }

    let pkg_stem = source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("UT99Package")
        .to_string();
    let source = CharacterSource::Ue1Package {
        path: source_path.display().to_string(),
        package_name: pkg_stem,
        object_name: mesh_name.map(String::from),
    };

    // Prefer UE1 SkeletalMesh when explicitly requested or present in the package.
    let has_skeletal = pkg.exports.iter().any(|e| {
        export_class_name(&pkg, e).eq_ignore_ascii_case("SkeletalMesh")
            && mesh_name.is_none_or(|n| e.object_name.eq_ignore_ascii_case(n))
    });

    let mut notes = Vec::new();
    if has_skeletal {
        let mut closure =
            load_ue1_skeletal_closure(source, &pkg, &data, mesh_name, &extra_refs, &search_dirs)?;
        let aliased = alias_ut99_ut2004_slots(&mut closure.character.animations);
        if aliased > 0 {
            notes.push(format!(
                "mapped {aliased} UT2004 core animation slot(s) from UT99 skeletal animations"
            ));
        }
        return Ok(PortSourceBundle {
            game: SourceGame::Ut99,
            closure,
            attach_tags: Vec::new(),
            stock_anim_link: None,
            notes,
        });
    }

    // Vertex-animated UE1 character (`LodMesh` / `Mesh`): sample motion frames
    // for rigid-island attachment, extract clean upright `Wave[0]` bind frame,
    // align to stock UT2004 donor scale/orientation WITHOUT distorting any
    // low-poly vertex positions, fit the 26 UT2004 Biped bones directly onto
    // UT99's own limbs, skin with deterministic parent-child capsules, and
    // retarget stock UT2004 Biped animations onto the fitted UT99 skeleton.
    let mut closure =
        load_ue1_vertex_closure(source, &pkg, &data, mesh_name, &extra_refs, &search_dirs)?;
    let sampled_frames = sample_vertex_frames(&closure.character, 24);
    let chosen_frame = bake_neutral_standing_frame(&mut closure.character);
    if let Some(ref seq_name) = chosen_frame {
        notes.push(format!(
            "extracted UT99 standing bind pose from vertex sequence `{seq_name}`"
        ));
    }

    let donor = load_donor_ut2004_rig(&closure.character.name, ut2004_root);
    align_vertex_mesh_to_donor(
        &mut closure.character,
        &donor.bind_pts,
        donor.placement.as_ref(),
    );

    let (weighted, fitted_retargeted) = if let Some((w, skel, anims)) = fit_and_retarget_ut99_biped(
        &mut closure.character,
        &donor.skeleton,
        &donor.anims,
        &sampled_frames,
    ) {
        closure.character.skeleton = skel;
        closure.character.sync_mesh_skeleton();
        closure.character.animations = anims;
        closure.character.mesh.legacy_placement = donor.placement;
        (w, true)
    } else {
        let w = skin_vertex_mesh_to_skeleton(&mut closure.character, &donor.skeleton);
        closure.character.skeleton = donor.skeleton;
        closure.character.sync_mesh_skeleton();
        closure.character.animations = donor.anims;
        closure.character.mesh.legacy_placement = donor.placement;
        (w, false)
    };

    notes.push(format!(
        "auto-rigged UT99 vertex mesh ({weighted} vertices) onto {} skeleton{}",
        donor.label,
        if fitted_retargeted {
            " (undistorted bind mesh + fitted Biped bones + retargeted stock animations)"
        } else {
            ""
        }
    ));

    Ok(PortSourceBundle {
        game: SourceGame::Ut99,
        closure,
        attach_tags: Vec::new(),
        stock_anim_link: if fitted_retargeted {
            None
        } else {
            donor.anim_link
        },
        notes,
    })
}

/// Apply the cleanest upright standing vertex frame (e.g. `StillSmFr`,
/// `StillFrRp`, `Still`, `Breath`, `Walk`) onto the base vertex array and drop
/// vertex morph targets so the mesh exports as a clean skeletal `.psk`.
fn bake_neutral_standing_frame(character: &mut IrCharacter) -> Option<String> {
    // Prefer `Wave` frame 0 (classic UT99/UE1 upright pose with level feet and
    // both arms hanging straight down clear of the torso), then `Victory1` /
    // `Taunt1`, before combat-stance `Breath1` / `StillSmFr`.
    const PREFERRED: &[&str] = &[
        "Wave",
        "Victory1",
        "Taunt1",
        "Breath1",
        "Breath2",
        "Breath",
        "Still",
        "StillSmFr",
        "StillFrRp",
        "WalkSm",
        "Walk",
        "All",
    ];

    let picked_seq = PREFERRED.iter().find_map(|pat| {
        character
            .mesh
            .morph_sequences
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(pat))
            .or_else(|| {
                let pl = pat.to_ascii_lowercase();
                character
                    .mesh
                    .morph_sequences
                    .iter()
                    .find(|s| s.name.to_ascii_lowercase().contains(&pl))
            })
    });

    let chosen_name = picked_seq.map(|s| s.name.clone());
    if let Some(seq) = picked_seq {
        // `morph_targets[i]` corresponds to vertex frame `i + 1` (frame 0 is base).
        let frame_idx = seq.start_frame as usize;
        if frame_idx > 0 {
            if let Some(mt) = character.mesh.morph_targets.get(frame_idx - 1) {
                if mt.position_deltas.len() == character.mesh.vertices.len() {
                    for (v, d) in character
                        .mesh
                        .vertices
                        .iter_mut()
                        .zip(mt.position_deltas.iter())
                    {
                        v.position[0] += d[0];
                        v.position[1] += d[1];
                        v.position[2] += d[2];
                    }
                }
            }
        }
    }

    character.mesh.morph_targets.clear();
    character.mesh.morph_sequences.clear();
    chosen_name
}

struct DonorSpec {
    ukx: &'static str,
    mesh: &'static str,
    anim_pkg: &'static str,
    anim_name: &'static str,
}

fn pick_donor_spec(name: &str) -> DonorSpec {
    let lower = name.to_ascii_lowercase();
    if lower.contains("female")
        || lower.contains("sgirl")
        || lower.contains("fcommando")
        || lower.contains("girl")
        || lower.contains("woman")
        || lower.contains("abbey")
    {
        DonorSpec {
            ukx: "HumanFemaleA.ukx",
            mesh: "MercFemaleA",
            anim_pkg: "HumanFemaleA",
            anim_name: "BipedFemaleA",
        }
    } else if lower.contains("skaarj") || lower.contains("tskm") {
        DonorSpec {
            ukx: "SkaarjAnims.ukx",
            mesh: "Skaarj2",
            anim_pkg: "SkaarjAnims",
            anim_name: "SkaarjAnims",
        }
    } else if lower.contains("boss") || lower.contains("xan") || lower.contains("bot") {
        DonorSpec {
            ukx: "Bot.ukx",
            mesh: "BotA",
            anim_pkg: "Bot",
            anim_name: "Bot",
        }
    } else {
        DonorSpec {
            ukx: "HumanMaleA.ukx",
            mesh: "MercMaleD",
            anim_pkg: "HumanMaleA",
            anim_name: "BipedMaleA",
        }
    }
}

struct DonorRig {
    skeleton: IrSkeleton,
    bind_pts: Vec<V3>,
    anims: Vec<IrAnimSequence>,
    placement: Option<LegacyMeshPlacement>,
    anim_link: Option<AnimationLink>,
    label: String,
}

/// Load a stock UT2004 donor skeleton, bind-pose vertices, and animations from
/// `ut2004_root`, falling back to a clean procedural UT2004 Biped skeleton when
/// running offline without a UT2004 install.
fn load_donor_ut2004_rig(char_name: &str, ut2004_root: Option<&Path>) -> DonorRig {
    let spec = pick_donor_spec(char_name);
    if let Some(root) = ut2004_root {
        let ukx_path = root.join("Animations").join(spec.ukx);
        if let Ok(bytes) = std::fs::read(&ukx_path) {
            if let Ok(pkg) = Package::parse(&bytes) {
                if let Ok(ch) = ue2::read_character_named(&pkg, &bytes, Some(spec.mesh)) {
                    let bind_pts: Vec<V3> = ch.mesh.vertices.iter().map(|v| v.position).collect();
                    let placement = ch.mesh.legacy_placement;
                    let link = AnimationLink {
                        package: spec.anim_pkg.into(),
                        animation: spec.anim_name.into(),
                    };
                    let label = format!("{}.{}", spec.anim_pkg, spec.mesh);
                    return DonorRig {
                        skeleton: ch.skeleton,
                        bind_pts,
                        anims: ch.animations,
                        placement,
                        anim_link: Some(link),
                        label,
                    };
                }
            }
        }
    }

    // Offline fallback: clean procedural UT2004 Biped skeleton (`~90 UU` tall,
    // feet at `z = 0`, pelvis at `z = 48`, head at `z = 82`).
    let skel = procedural_ut2004_biped();
    let pts = vec![
        [-12.0, -16.0, 0.0],
        [12.0, 16.0, 0.0],
        [-10.0, -14.0, 90.0],
        [10.0, 14.0, 90.0],
    ];
    DonorRig {
        skeleton: skel,
        bind_pts: pts,
        anims: Vec::new(),
        placement: None,
        anim_link: None,
        label: "procedural UT2004 Biped (offline)".into(),
    }
}

fn procedural_ut2004_biped() -> IrSkeleton {
    let defs: &[(&str, i32, V3)] = &[
        ("Bip01", -1, [0.0, 0.0, 48.0]),
        ("Bip01 Pelvis", 0, [0.0, 0.0, 0.0]),
        ("Bip01 Spine", 1, [0.0, 0.0, 8.0]),
        ("Bip01 Spine1", 2, [0.0, 0.0, 9.0]),
        ("Bip01 Spine2", 3, [0.0, 0.0, 9.0]),
        ("Bip01 Neck", 4, [0.0, 0.0, 5.0]),
        ("Bip01 Head", 5, [0.0, 0.0, 8.0]),
        ("Bip01 L Clavicle", 4, [0.0, -5.0, 2.0]),
        ("Bip01 L UpperArm", 7, [0.0, -9.0, 0.0]),
        ("Bip01 L Forearm", 8, [0.0, -14.0, -2.0]),
        ("Bip01 L Hand", 9, [0.0, -13.0, -1.0]),
        ("Bip01 R Clavicle", 4, [0.0, 5.0, 2.0]),
        ("Bip01 R UpperArm", 11, [0.0, 9.0, 0.0]),
        ("Bip01 R Forearm", 12, [0.0, 14.0, -2.0]),
        ("Bip01 R Hand", 13, [0.0, 13.0, -1.0]),
        ("Bone_weapon", 14, [4.0, 0.0, 0.0]),
        ("Bip01 L Thigh", 1, [0.0, -7.0, -4.0]),
        ("Bip01 L Calf", 16, [0.0, 0.0, -20.0]),
        ("Bip01 L Foot", 17, [0.0, 0.0, -21.0]),
        ("Bip01 R Thigh", 1, [0.0, 7.0, -4.0]),
        ("Bip01 R Calf", 19, [0.0, 0.0, -20.0]),
        ("Bip01 R Foot", 20, [0.0, 0.0, -21.0]),
    ];
    let mut skel = IrSkeleton::default();
    for &(name, parent, pos) in defs {
        skel.bones.push(IrBone {
            name: name.into(),
            parent,
            bind_translation: pos,
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
    }
    skel
}

/// Rotate a UT99 vertex mesh into the donor skeleton's raw mesh facing
/// (undoing the donor's `legacy_placement.rotation`, e.g. UT2004's `yaw = -16384`),
/// then uniformly scale and translate it so height, XY center, and sole Z match
/// the donor UT2004 bind-pose mesh exactly.
fn align_vertex_mesh_to_donor(
    character: &mut IrCharacter,
    donor_pts: &[V3],
    donor_placement: Option<&LegacyMeshPlacement>,
) {
    if character.mesh.vertices.is_empty() || donor_pts.is_empty() {
        return;
    }

    // Rotate UT99 mesh (+X forward) by inverse of donor's mesh-to-pawn rotation
    // so UT99 forward lands directly on the donor's raw mesh-space forward.
    if let Some(lp) = donor_placement {
        let [pitch, yaw, roll] = lp.rotation;
        if pitch != 0 || yaw != 0 || roll != 0 {
            let inv_rot = qconj(rotator_quat(lp.rotation));
            for v in &mut character.mesh.vertices {
                v.position = qrot(inv_rot, v.position);
                v.normal = qrot(inv_rot, v.normal);
            }
        }
    }

    let src_pts: Vec<V3> = character.mesh.vertices.iter().map(|v| v.position).collect();
    let (slo, shi) = bounds(&src_pts);
    let s_floor = floor_z(&src_pts);
    let s_h = (shi[2] - s_floor).max(1e-3);
    let s_cx = 0.5 * (slo[0] + shi[0]);
    let s_cy = 0.5 * (slo[1] + shi[1]);

    let (dlo, dhi) = bounds(donor_pts);
    let d_floor = floor_z(donor_pts);
    let d_h = (dhi[2] - d_floor).max(1e-3);
    let d_cx = 0.5 * (dlo[0] + dhi[0]);
    let d_cy = 0.5 * (dlo[1] + dhi[1]);

    let s = d_h / s_h;
    for v in &mut character.mesh.vertices {
        v.position = [
            (v.position[0] - s_cx) * s + d_cx,
            (v.position[1] - s_cy) * s + d_cy,
            (v.position[2] - s_floor) * s + d_floor,
        ];
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LimbZone {
    Core,
    LeftArm,
    RightArm,
    LeftLeg,
    RightLeg,
}

fn classify_deform_bone(name: &str) -> Option<LimbZone> {
    let n = name.to_ascii_lowercase();
    let tokens: Vec<&str> = n
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    // Skip attachment sockets, aliases, fingers, toes, facial bones, and twist helpers.
    for skip in [
        "weapon", "finger", "thumb", "toe", "nub", "dummy", "twist", "roll", "jaw", "brow",
        "cheek", "tongue", "hair", "pony", "cloth", "skirt", "cape", "pack", "attach", "socket",
    ] {
        if n.contains(skip) {
            return None;
        }
    }
    // Word-level skip for short substrings that appear inside valid bone names
    // (e.g. "ear" in "forearm", "ik" in "spike", "eye"/"lip").
    for tok in &tokens {
        if matches!(
            *tok,
            "ear" | "ears" | "eye" | "eyes" | "lip" | "lips" | "ik"
        ) {
            return None;
        }
    }
    // Skip short UT2004 alias leaf bones (`lhand`, `rhand`, `lfoot`, `rfoot`, `head`, `spine`, etc.)
    // when canonical `Bip01 *` bones exist — we want the real hierarchical deform chain.
    if matches!(
        n.as_str(),
        "head"
            | "spine"
            | "lhand"
            | "rhand"
            | "lfoot"
            | "rfoot"
            | "lthigh"
            | "rthigh"
            | "lfarm"
            | "rfarm"
    ) {
        return None;
    }

    let is_left = n.contains(" l ") || n.contains("_l") || n.contains("left");
    let is_right = n.contains(" r ") || n.contains("_r") || n.contains("right");

    if n.contains("clavicle")
        || n.contains("upperarm")
        || n.contains("forearm")
        || n.contains("hand")
        || n.contains("shoulder")
        || n.contains("arm")
    {
        if is_left {
            return Some(LimbZone::LeftArm);
        }
        if is_right {
            return Some(LimbZone::RightArm);
        }
    }
    if n.contains("thigh") || n.contains("calf") || n.contains("foot") || n.contains("shin") {
        if is_left {
            return Some(LimbZone::LeftLeg);
        }
        if is_right {
            return Some(LimbZone::RightLeg);
        }
    }
    if n.contains("pelvis")
        || n.contains("spine")
        || n.contains("neck")
        || n.contains("head")
        || n.contains("hips")
        || n == "bip01"
    {
        return Some(LimbZone::Core);
    }
    None
}

fn point_segment_dist(p: V3, a: V3, b: V3) -> f32 {
    let ab = sub(b, a);
    let ab2 = dot(ab, ab);
    if ab2 < 1e-8 {
        return len(sub(p, a));
    }
    let t = (dot(sub(p, a), ab) / ab2).clamp(0.0, 1.0);
    let proj = [a[0] + ab[0] * t, a[1] + ab[1] * t, a[2] + ab[2] * t];
    len(sub(p, proj))
}

/// Automatically skin every vertex of `character.mesh` onto `donor_skeleton`
/// using anatomical bone-segment distance with left/right limb isolation
/// (up to 4 normalized weights per vertex).
pub fn skin_vertex_mesh_to_skeleton(
    character: &mut IrCharacter,
    donor_skeleton: &IrSkeleton,
) -> usize {
    skin_vertex_mesh_to_pose(character, donor_skeleton, None)
}

/// Skin `character.mesh` against `donor_skeleton` evaluated in `match_pose`
/// (frame 0) and inverse-skin vertices from `match_pose` back into the donor's
/// bind pose when `match_pose` is supplied.
pub fn skin_vertex_mesh_to_pose(
    character: &mut IrCharacter,
    donor_skeleton: &IrSkeleton,
    match_pose: Option<&IrAnimSequence>,
) -> usize {
    let mut temp_mesh = crate::ir::IrSkeletalMesh::new("donor");
    temp_mesh.skeleton = donor_skeleton.clone();
    let donor_rig = Rig::new(&temp_mesh);
    let skin_globals = match match_pose {
        Some(seq) => donor_rig.globals_at(Some(seq), 0.0),
        None => donor_rig.bind_global.clone(),
    };

    // Measure pelvis center & actual horizontal lateral vector `left - right`
    // so left/right limb isolation works cleanly in any mesh-space yaw (e.g.
    // UT2004 HumanMaleA faces +Y in raw mesh space so lateral is X, not Y).
    let mut segments: Vec<(usize, LimbZone, V3, V3)> = Vec::new();
    let mut pelvis_pos = [0.0f32; 3];
    let mut left_sum = [0.0f32; 3];
    let mut left_count = 0usize;
    let mut right_sum = [0.0f32; 3];
    let mut right_count = 0usize;

    for (idx, bone) in donor_skeleton.bones.iter().enumerate() {
        let Some(zone) = classify_deform_bone(&bone.name) else {
            continue;
        };
        let pos = skin_globals[idx].t;
        if bone.name.to_ascii_lowercase().contains("pelvis")
            || bone.name.eq_ignore_ascii_case("bip01")
        {
            pelvis_pos = pos;
        }
        match zone {
            LimbZone::LeftArm | LimbZone::LeftLeg => {
                left_sum[0] += pos[0];
                left_sum[1] += pos[1];
                left_sum[2] += pos[2];
                left_count += 1;
            }
            LimbZone::RightArm | LimbZone::RightLeg => {
                right_sum[0] += pos[0];
                right_sum[1] += pos[1];
                right_sum[2] += pos[2];
                right_count += 1;
            }
            LimbZone::Core => {}
        }
        // Build segment from bone -> child (or parent -> bone for leaves).
        let child_pos = donor_skeleton
            .bones
            .iter()
            .enumerate()
            .find(|(_, cb)| cb.parent == idx as i32 && classify_deform_bone(&cb.name).is_some())
            .map(|(ci, _)| skin_globals[ci].t);
        let (a, b) = if let Some(cp) = child_pos {
            (pos, cp)
        } else if bone.parent >= 0 && (bone.parent as usize) < skin_globals.len() {
            let pp = skin_globals[bone.parent as usize].t;
            // Extend slightly past leaf joint so hands/feet/head wrap cleanly.
            let tip = [
                pos[0] + (pos[0] - pp[0]) * 0.25,
                pos[1] + (pos[1] - pp[1]) * 0.25,
                pos[2] + (pos[2] - pp[2]) * 0.25,
            ];
            (pos, tip)
        } else {
            (pos, pos)
        };
        segments.push((idx, zone, a, b));
    }

    // Fallback: if skeleton has non-standard bone names, use all bones as Core.
    if segments.is_empty() {
        for (idx, _) in donor_skeleton.bones.iter().enumerate() {
            let p = skin_globals[idx].t;
            segments.push((idx, LimbZone::Core, p, p));
        }
    }

    let lat_axis: V3 = if left_count > 0 && right_count > 0 {
        let lmean = scale(left_sum, 1.0 / left_count as f32);
        let rmean = scale(right_sum, 1.0 / right_count as f32);
        let diff = [lmean[0] - rmean[0], lmean[1] - rmean[1], 0.0];
        let l = len(diff);
        if l > 1e-4 {
            scale(diff, 1.0 / l)
        } else {
            [0.0, -1.0, 0.0]
        }
    } else {
        [0.0, -1.0, 0.0]
    };

    // Measure shoulder half-width (distance from pelvis to UpperArm along lat_axis)
    // so torso vertices never grab Forearm/Hand weights and outer arm vertices
    // never stay half-glued to Spine2 when unfolding into T-pose.
    let shoulder_half_w = donor_skeleton
        .bones
        .iter()
        .enumerate()
        .filter(|(_, b)| {
            let n = b.name.to_ascii_lowercase();
            n.contains("upperarm") || n.contains("shoulder")
        })
        .map(|(idx, _)| dot(sub(skin_globals[idx].t, pelvis_pos), lat_axis).abs())
        .fold(0.0f32, f32::max);

    let is_relaxed_pose =
        match_pose.is_none_or(|seq| !seq.name.to_ascii_lowercase().contains("rifle"));

    let eps = 1.5f32;
    let mut weighted = 0usize;
    for v in &mut character.mesh.vertices {
        let p = v.position;
        let lat_signed = dot(sub(p, pelvis_pos), lat_axis);
        let lat_abs = lat_signed.abs();
        let mut scored: Vec<(usize, f32)> = segments
            .iter()
            .map(|&(bone_idx, zone, a, b)| {
                let mut d = point_segment_dist(p, a, b);
                // Penalize cross-side limb bleed so left vertices never attach to
                // right legs/arms and vice versa.
                match zone {
                    LimbZone::LeftArm | LimbZone::LeftLeg if lat_signed < -1.0 => {
                        d += 30.0;
                    }
                    LimbZone::RightArm | LimbZone::RightLeg if lat_signed > 1.0 => {
                        d += 30.0;
                    }
                    _ => {}
                }
                // Only apply torso-vs-outer-arm lateral separation on relaxed
                // poses where arms sit outside the torso (not rifle-at-chest poses).
                if is_relaxed_pose && shoulder_half_w > 4.0 && p[2] > pelvis_pos[2] + 4.0 {
                    if zone == LimbZone::Core && lat_abs > shoulder_half_w * 0.92 {
                        d += 22.0;
                    }
                    if matches!(zone, LimbZone::LeftArm | LimbZone::RightArm)
                        && lat_abs < shoulder_half_w * 0.60
                    {
                        let bn = donor_skeleton.bones[bone_idx].name.to_ascii_lowercase();
                        if !bn.contains("clavicle") {
                            d += 22.0;
                        }
                    }
                }
                // Penalize attaching vertices far below pelvis to arms, or high
                // torso vertices to legs.
                if matches!(zone, LimbZone::LeftArm | LimbZone::RightArm)
                    && p[2] < pelvis_pos[2] - 8.0
                {
                    d += 25.0;
                }
                if matches!(zone, LimbZone::LeftLeg | LimbZone::RightLeg)
                    && p[2] > pelvis_pos[2] + 8.0
                {
                    d += 25.0;
                }
                let w = 1.0 / (d + eps).powi(3);
                (bone_idx, w)
            })
            .collect();

        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        scored.truncate(4);
        // Drop tiny tail weights (< 8% of strongest) for crisp deformation.
        if let Some(&(_, best)) = scored.first() {
            scored.retain(|&(_, w)| w >= best * 0.08);
        }
        let sum: f32 = scored.iter().map(|&(_, w)| w).sum();
        v.influences = if sum > 1e-9 {
            scored
                .into_iter()
                .map(|(bone, w)| IrInfluence {
                    bone: bone as u32,
                    weight: w / sum,
                })
                .collect()
        } else {
            vec![IrInfluence {
                bone: 0,
                weight: 1.0,
            }]
        };
        weighted += 1;
    }

    // If skinned against a posed donor frame (e.g. Idle_Rifle), inverse-skin
    // vertices back into the donor's bind pose so the exported `.psk` rests in
    // UT2004's clean T/A-pose and reproduces the UT99 pose when animated.
    if match_pose.is_some() {
        let to_bind: Vec<super::pose::Xf> = donor_rig
            .bind_global
            .iter()
            .zip(skin_globals.iter())
            .map(|(b, p)| b.mul(&p.inverse()))
            .collect();
        for v in &mut character.mesh.vertices {
            let mut bp = [0.0f32; 3];
            let mut bn = [0.0f32; 3];
            let mut wsum = 0.0f32;
            for inf in &v.influences {
                let bi = inf.bone as usize;
                if let Some(xf) = to_bind.get(bi) {
                    let tp = xf.apply(v.position);
                    let tn = qrot(xf.q, v.normal);
                    bp[0] += tp[0] * inf.weight;
                    bp[1] += tp[1] * inf.weight;
                    bp[2] += tp[2] * inf.weight;
                    bn[0] += tn[0] * inf.weight;
                    bn[1] += tn[1] * inf.weight;
                    bn[2] += tn[2] * inf.weight;
                    wsum += inf.weight;
                }
            }
            if wsum > 1e-6 {
                v.position = scale(bp, 1.0 / wsum);
                v.normal = scale(bn, 1.0 / wsum);
            }
        }
    }

    // Ensure normals stay valid unit vectors after alignment.
    for v in &mut character.mesh.vertices {
        let nl = len(v.normal);
        if nl > 1e-6 {
            v.normal = scale(v.normal, 1.0 / nl);
        }
    }

    weighted
}

/// Sample up to `max_frames` evenly spaced full vertex positions from
/// `morph_targets` before baking a single bind frame (used to rigidly attach
/// small detached accessory islands like headsets or shoulder pads).
fn sample_vertex_frames(character: &IrCharacter, max_frames: usize) -> Vec<Vec<V3>> {
    let n_verts = character.mesh.vertices.len();
    let targets = &character.mesh.morph_targets;
    if n_verts == 0 || targets.is_empty() || max_frames == 0 {
        return Vec::new();
    }
    let step = (targets.len() / max_frames).max(1);
    let mut frames = Vec::new();
    for mt in targets.iter().step_by(step).take(max_frames) {
        if mt.position_deltas.len() != n_verts {
            continue;
        }
        let pts: Vec<V3> = character
            .mesh
            .vertices
            .iter()
            .zip(mt.position_deltas.iter())
            .map(|(v, d)| {
                [
                    v.position[0] + d[0],
                    v.position[1] + d[1],
                    v.position[2] + d[2],
                ]
            })
            .collect();
        frames.push(pts);
    }
    frames
}

#[derive(Copy, Clone)]
struct DijkState {
    dist: f32,
    node: usize,
}
impl PartialEq for DijkState {
    fn eq(&self, other: &Self) -> bool {
        self.dist.to_bits() == other.dist.to_bits() && self.node == other.node
    }
}
impl Eq for DijkState {}
impl PartialOrd for DijkState {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for DijkState {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .dist
            .total_cmp(&self.dist)
            .then_with(|| other.node.cmp(&self.node))
    }
}

fn multi_source_dijkstra(
    adj: &[Vec<(usize, f32)>],
    seeds: &[(usize, usize)],
) -> (Vec<f32>, Vec<usize>, Vec<i32>) {
    let n = adj.len();
    let mut dist = vec![f32::INFINITY; n];
    let mut owner = vec![usize::MAX; n];
    let mut prev = vec![-1i32; n];
    let mut pq = BinaryHeap::new();
    for &(node, label) in seeds {
        if node < n && dist[node] > 0.0 {
            dist[node] = 0.0;
            owner[node] = label;
            pq.push(DijkState { dist: 0.0, node });
        }
    }
    while let Some(DijkState { dist: d, node: u }) = pq.pop() {
        if d > dist[u] {
            continue;
        }
        let lab = owner[u];
        for &(v, w) in &adj[u] {
            let nd = d + w;
            if nd < dist[v] {
                dist[v] = nd;
                owner[v] = lab;
                prev[v] = u as i32;
                pq.push(DijkState { dist: nd, node: v });
            }
        }
    }
    (dist, owner, prev)
}

fn trace_path(prev: &[i32], mut cur: usize) -> Vec<usize> {
    let mut path = Vec::new();
    let limit = prev.len();
    for _ in 0..limit {
        path.push(cur);
        let p = prev[cur];
        if p < 0 {
            break;
        }
        cur = p as usize;
    }
    path
}

/// Find a donor skeleton bone index by case-insensitive exact or substring name.
fn find_donor_bone(skel: &IrSkeleton, names: &[&str]) -> Option<usize> {
    for &nm in names {
        if let Some(i) = skel
            .bones
            .iter()
            .position(|b| b.name.eq_ignore_ascii_case(nm))
        {
            return Some(i);
        }
    }
    for &nm in names {
        let low = nm.to_ascii_lowercase();
        if let Some(i) = skel
            .bones
            .iter()
            .position(|b| b.name.to_ascii_lowercase().contains(&low))
        {
            return Some(i);
        }
    }
    None
}

/// Zero-distortion UT99/UE1 low-poly auto-rigger & stock UT2004 Biped retargeter
/// (Route B from `UT99 Characters for UT2004` `bake_ut99_rig.py`):
///
/// 1. Keeps the low-poly UT99 `Wave[0]` bind mesh 100% undistorted (no forced
///    vertex unfolding into T-pose, eliminating shoulder wedges, armpit crushes,
///    and jaw spikes on ~300-vertex UE1 meshes).
/// 2. Centers the mesh on its true head/torso midline, segments Head / Core /
///    L_Arm / R_Arm / L_Leg / R_Leg with strict head-column & pelvis-ring guards
///    plus topological arm reachability and single-vertex island smoothing.
/// 3. Fits the 26 UT2004 Biped bone positions & bind orientations directly onto
///    UT99's own `Wave[0]` limb axes.
/// 4. Skins every vertex with deterministic smoothstep parent-child capsule
///    weights (`<= 2` adjacent bones, zero cross-limb bleed).
/// 5. Retargets all stock UT2004 `BipedMaleA`/`BipedFemaleA` sequences onto the
///    fitted UT99 skeleton (`W_ut99_f[b] = W_stock_f[b]` with UT99's own bind
///    bone lengths and pelvis height ratio).
fn fit_and_retarget_ut99_biped(
    character: &mut IrCharacter,
    donor_skeleton: &IrSkeleton,
    donor_anims: &[IrAnimSequence],
    sampled_frames: &[Vec<V3>],
) -> Option<(usize, IrSkeleton, Vec<IrAnimSequence>)> {
    let n_verts = character.mesh.vertices.len();
    if n_verts < 24 || character.mesh.indices.len() < 36 || donor_anims.is_empty() {
        return None;
    }

    // Look up the canonical UT2004 donor Biped bones.
    let b_pelvis = find_donor_bone(donor_skeleton, &["Bip01 Pelvis", "Bip01"])?;
    let b_spine = find_donor_bone(donor_skeleton, &["Bip01 Spine"]).unwrap_or(b_pelvis);
    let b_spine1 = find_donor_bone(donor_skeleton, &["Bip01 Spine1"]).unwrap_or(b_spine);
    let b_spine2 = find_donor_bone(donor_skeleton, &["Bip01 Spine2"]).unwrap_or(b_spine1);
    let b_neck = find_donor_bone(donor_skeleton, &["Bip01 Neck"]).unwrap_or(b_spine2);
    let b_head = find_donor_bone(donor_skeleton, &["Bip01 Head"])?;
    let b_lclav = find_donor_bone(donor_skeleton, &["Bip01 L Clavicle"]).unwrap_or(b_spine2);
    let b_luarm = find_donor_bone(donor_skeleton, &["Bip01 L UpperArm"])?;
    let b_lfarm = find_donor_bone(donor_skeleton, &["Bip01 L Forearm"])?;
    let b_lhand = find_donor_bone(donor_skeleton, &["Bip01 L Hand"])?;
    let b_lfing = find_donor_bone(donor_skeleton, &["Bip01 L Finger0"]);
    let b_rclav = find_donor_bone(donor_skeleton, &["Bip01 R Clavicle"]).unwrap_or(b_spine2);
    let b_ruarm = find_donor_bone(donor_skeleton, &["Bip01 R UpperArm"])?;
    let b_rfarm = find_donor_bone(donor_skeleton, &["Bip01 R Forearm"])?;
    let b_rhand = find_donor_bone(donor_skeleton, &["Bip01 R Hand"])?;
    let b_rfing = find_donor_bone(donor_skeleton, &["Bip01 R Finger0"]);
    let b_lthigh = find_donor_bone(donor_skeleton, &["Bip01 L Thigh"])?;
    let b_lcalf = find_donor_bone(donor_skeleton, &["Bip01 L Calf"])?;
    let b_lfoot = find_donor_bone(donor_skeleton, &["Bip01 L Foot"])?;
    let b_ltoe = find_donor_bone(donor_skeleton, &["Bip01 L Toe0"]);
    let b_rthigh = find_donor_bone(donor_skeleton, &["Bip01 R Thigh"])?;
    let b_rcalf = find_donor_bone(donor_skeleton, &["Bip01 R Calf"])?;
    let b_rfoot = find_donor_bone(donor_skeleton, &["Bip01 R Foot"])?;
    let b_rtoe = find_donor_bone(donor_skeleton, &["Bip01 R Toe0"]);

    let mut temp_mesh = crate::ir::IrSkeletalMesh::new("donor");
    temp_mesh.skeleton = donor_skeleton.clone();
    let donor_rig = Rig::new(&temp_mesh);
    let dg = &donor_rig.bind_global;
    let n_bones = donor_skeleton.bones.len();

    // Lateral unit axis pointing toward donor LEFT (`L_UpperArm - R_UpperArm`).
    let lat_raw = sub(dg[b_luarm].t, dg[b_ruarm].t);
    let lat_axis = normalize([lat_raw[0], lat_raw[1], 0.0])?;
    let pel_pos = dg[b_pelvis].t;

    // 0. Center the mesh laterally on its own head/upper-torso median (UT99
    //    `Wave[0]` sits slightly off-center in raw mesh space; centering by
    //    head/torso median instead of raw bbox puts both shoulders & head
    //    dead symmetric over `Bip01 Pelvis`).
    let raw_pts: Vec<V3> = character.mesh.vertices.iter().map(|v| v.position).collect();
    let (_, hi0) = bounds(&raw_pts);
    let z0_init = floor_z(&raw_pts);
    let h0 = (hi0[2] - z0_init).max(1.0);
    let mut head_lats: Vec<f32> = raw_pts
        .iter()
        .filter(|p| p[2] >= z0_init + 0.82 * h0)
        .map(|&p| dot(sub(p, pel_pos), lat_axis))
        .collect();
    if !head_lats.is_empty() {
        head_lats.sort_by(|a, b| a.total_cmp(b));
        let lat_shift = head_lats[head_lats.len() / 2];
        if lat_shift.abs() > 0.2 && lat_shift.abs() < 40.0 {
            let delta = scale(lat_axis, -lat_shift);
            for v in &mut character.mesh.vertices {
                v.position = add(v.position, delta);
            }
        }
    }

    // 1. Weld coincident UV-seam vertices into unique 3D vertices.
    let mut weld_map: HashMap<(i32, i32, i32), usize> = HashMap::new();
    let mut weld_of = vec![0usize; n_verts];
    let mut wpos: Vec<V3> = Vec::new();
    let mut w2orig: Vec<usize> = Vec::new();
    for (i, v) in character.mesh.vertices.iter().enumerate() {
        let key = (
            (v.position[0] * 100.0).round() as i32,
            (v.position[1] * 100.0).round() as i32,
            (v.position[2] * 100.0).round() as i32,
        );
        let wi = *weld_map.entry(key).or_insert_with(|| {
            let id = wpos.len();
            wpos.push(v.position);
            w2orig.push(i);
            id
        });
        weld_of[i] = wi;
    }
    let nw = wpos.len();
    if nw < 24 {
        return None;
    }

    // 2. Build weighted triangle-edge adjacency graph.
    let mut edge_sets: Vec<HashMap<usize, f32>> = vec![HashMap::new(); nw];
    for tri in character.mesh.indices.as_chunks::<3>().0 {
        let a = weld_of.get(tri[0] as usize).copied()?;
        let b = weld_of.get(tri[1] as usize).copied()?;
        let c = weld_of.get(tri[2] as usize).copied()?;
        for (u, v) in [(a, b), (b, c), (c, a)] {
            if u != v {
                let d = len(sub(wpos[u], wpos[v])).max(1e-4);
                edge_sets[u].insert(v, d);
                edge_sets[v].insert(u, d);
            }
        }
    }
    let mut adj: Vec<Vec<(usize, f32)>> = edge_sets
        .into_iter()
        .map(|m| m.into_iter().collect())
        .collect();

    // Find connected components; bridge detached accessory islands onto the
    // main body using lowest distance variance across sampled animation frames.
    let mut vis = vec![false; nw];
    let mut comps: Vec<Vec<usize>> = Vec::new();
    for start in 0..nw {
        if vis[start] {
            continue;
        }
        let mut q = VecDeque::new();
        let mut comp = Vec::new();
        vis[start] = true;
        q.push_back(start);
        while let Some(u) = q.pop_front() {
            comp.push(u);
            for &(nb, _) in &adj[u] {
                if !vis[nb] {
                    vis[nb] = true;
                    q.push_back(nb);
                }
            }
        }
        comps.push(comp);
    }
    comps.sort_by_key(|c| std::cmp::Reverse(c.len()));
    let main_comp = comps[0].clone();
    if main_comp.len() < nw / 2 {
        return None;
    }
    for island in comps.iter().skip(1) {
        // Pick the main-body vertex that moves most rigidly with this island.
        let best_anchor = if !sampled_frames.is_empty() {
            let nf = sampled_frames.len() as f32;
            let island_centers: Vec<V3> = sampled_frames
                .iter()
                .map(|fr| {
                    let mut sum = [0.0f32; 3];
                    for &u in island {
                        let p = fr[w2orig[u]];
                        sum[0] += p[0];
                        sum[1] += p[1];
                        sum[2] += p[2];
                    }
                    scale(sum, 1.0 / island.len() as f32)
                })
                .collect();
            *main_comp
                .iter()
                .min_by(|&&a, &&b| {
                    let score = |m: usize| -> f32 {
                        let ds: Vec<f32> = sampled_frames
                            .iter()
                            .zip(island_centers.iter())
                            .map(|(fr, &ic)| len(sub(fr[w2orig[m]], ic)))
                            .collect();
                        let mean = ds.iter().sum::<f32>() / nf;
                        let var = ds.iter().map(|d| (d - mean) * (d - mean)).sum::<f32>() / nf;
                        mean + 3.0 * var.sqrt()
                    };
                    score(a).total_cmp(&score(b))
                })
                .unwrap_or(&main_comp[0])
        } else {
            let mut sum = [0.0f32; 3];
            for &u in island {
                sum = add(sum, wpos[u]);
            }
            let ic = scale(sum, 1.0 / island.len() as f32);
            *main_comp
                .iter()
                .min_by(|&&a, &&b| len(sub(wpos[a], ic)).total_cmp(&len(sub(wpos[b], ic))))
                .unwrap_or(&main_comp[0])
        };
        let closest_i = *island
            .iter()
            .min_by(|&&a, &&b| {
                len(sub(wpos[a], wpos[best_anchor]))
                    .total_cmp(&len(sub(wpos[b], wpos[best_anchor])))
            })
            .unwrap_or(&island[0]);
        adj[closest_i].push((best_anchor, 0.01));
        adj[best_anchor].push((closest_i, 0.01));
    }

    // 3. Measure overall bounds & find anatomical anchor seeds.
    let (lo, hi) = bounds(&wpos);
    let z0 = floor_z(&wpos);
    let h = (hi[2] - z0).max(1.0);
    let center = [0.5 * (lo[0] + hi[0]), 0.5 * (lo[1] + hi[1]), z0 + 0.64 * h];

    let chest_seed = *main_comp
        .iter()
        .filter(|&&u| wpos[u][2] >= z0 + 0.56 * h && wpos[u][2] <= z0 + 0.74 * h)
        .min_by(|&&a, &&b| {
            let da = len(sub(wpos[a], center));
            let db = len(sub(wpos[b], center));
            da.total_cmp(&db)
        })?;
    let head_seed = *main_comp
        .iter()
        .max_by(|&&a, &&b| wpos[a][2].total_cmp(&wpos[b][2]))?;

    let low_verts: Vec<usize> = main_comp
        .iter()
        .copied()
        .filter(|&u| wpos[u][2] <= z0 + 0.14 * h)
        .collect();
    if low_verts.len() < 2 {
        return None;
    }
    let l_foot_seed = *low_verts.iter().max_by(|&&a, &&b| {
        dot(sub(wpos[a], center), lat_axis).total_cmp(&dot(sub(wpos[b], center), lat_axis))
    })?;
    let r_foot_seed = *low_verts.iter().min_by(|&&a, &&b| {
        dot(sub(wpos[a], center), lat_axis).total_cmp(&dot(sub(wpos[b], center), lat_axis))
    })?;
    if l_foot_seed == r_foot_seed {
        return None;
    }

    // 4. Geodesic extremum discovery for BOTH hands (works even when arms cross
    //    the centerline over the belly or hold a rifle across the chest!).
    let (d_chest, _, prev_chest) = multi_source_dijkstra(&adj, &[(chest_seed, 0)]);
    let (d_feet, _, _) = multi_source_dijkstra(&adj, &[(l_foot_seed, 0), (r_foot_seed, 1)]);

    let arm_cands: Vec<usize> = main_comp
        .iter()
        .copied()
        .filter(|&u| {
            wpos[u][2] < z0 + 0.84 * h
                && wpos[u][2] > z0 + 0.41 * h
                && d_chest[u] < d_feet[u]
                && d_chest[u] > 0.14 * h
                && d_chest[u].is_finite()
        })
        .collect();
    let hand1 = *arm_cands
        .iter()
        .max_by(|&&a, &&b| d_chest[a].total_cmp(&d_chest[b]))?;
    let p1_full = trace_path(&prev_chest, hand1);
    if p1_full.len() < 4 {
        return None;
    }

    let mut excl_seeds: Vec<(usize, usize)> = vec![(chest_seed, 0)];
    for &u in &p1_full {
        excl_seeds.push((u, 0));
    }
    let (d_excl1, _, _) = multi_source_dijkstra(&adj, &excl_seeds);
    let hand2 = *arm_cands.iter().max_by(|&&a, &&b| {
        d_chest[a]
            .min(d_excl1[a])
            .total_cmp(&d_chest[b].min(d_excl1[b]))
    })?;
    let p2_full = trace_path(&prev_chest, hand2);
    if p2_full.len() < 4 {
        return None;
    }

    // Trim an arm path `[hand .. chest]` at the shoulder entry vertex (where the
    // arm joins the upper torso near shoulder height `>= z0 + 0.72 * h`).
    let trim_arm = |full: &[usize]| -> (Vec<usize>, usize, f32) {
        let mut sh_idx = full.len().saturating_sub(2).max(1);
        for (i, &u) in full.iter().enumerate() {
            if i >= 2 && wpos[u][2] >= z0 + 0.73 * h && d_chest[u] <= 0.28 * h {
                sh_idx = i;
                break;
            }
        }
        // Fallback: pick highest-Z point on the upper half of the path.
        if wpos[full[sh_idx]][2] < z0 + 0.70 * h {
            if let Some((best_i, _)) = full
                .iter()
                .enumerate()
                .skip(full.len() / 3)
                .max_by(|(_, &a), (_, &b)| wpos[a][2].total_cmp(&wpos[b][2]))
            {
                sh_idx = best_i.min(full.len() - 1);
            }
        }
        let sh_node = full[sh_idx];
        let sh_lat = dot(sub(wpos[sh_node], center), lat_axis);
        (full[..=sh_idx].to_vec(), sh_node, sh_lat)
    };

    let (arm1_path, sh1, sh1_lat) = trim_arm(&p1_full);
    let (arm2_path, sh2, sh2_lat) = trim_arm(&p2_full);
    // Assign Left vs Right strictly by SHOULDER lateral coordinate (not hand!).
    let (l_arm_path, l_sh_node, r_arm_path, r_sh_node) = if sh1_lat >= sh2_lat {
        (arm1_path, sh1, arm2_path, sh2)
    } else {
        (arm2_path, sh2, arm1_path, sh1)
    };

    // Trace leg paths (`foot -> chest`) and trim at hip height (`z0 + 0.50 * h`).
    let trim_leg = |foot: usize| -> (Vec<usize>, usize) {
        let full = trace_path(&prev_chest, foot);
        let mut hip_idx = full.len().saturating_sub(2).max(1);
        for (i, &u) in full.iter().enumerate() {
            if i >= 2 && wpos[u][2] >= z0 + 0.49 * h {
                hip_idx = i;
                break;
            }
        }
        (full[..=hip_idx].to_vec(), full[hip_idx])
    };
    let (l_leg_path, l_hip_node) = trim_leg(l_foot_seed);
    let (r_leg_path, r_hip_node) = trim_leg(r_foot_seed);

    // 5. Square up combat-stance yaw skew BEFORE region segmentation & unfolding!
    //    UT99 idle frames (`Breath1`, `StillSmFr`) often turn the soldier ~35 deg
    //    sideways (right shoulder/foot forward, left shoulder/foot back). Rotating
    //    the mesh around its XY center so `L_Shoulder - R_Shoulder` aligns with
    //    donor `lat_axis` puts BOTH shoulders and BOTH legs square on UT2004's rig.
    let sh_vec = sub(wpos[l_sh_node], wpos[r_sh_node]);
    if let Some(sh_dir) = normalize([sh_vec[0], sh_vec[1], 0.0]) {
        let cos_a = dot(sh_dir, lat_axis).clamp(-1.0, 1.0);
        let sin_a = sh_dir[0] * lat_axis[1] - sh_dir[1] * lat_axis[0];
        let yaw_rad = sin_a.atan2(cos_a);
        if yaw_rad.abs() > 0.03 && yaw_rad.abs() < 0.95 {
            let (s, c) = (0.5 * yaw_rad).sin_cos();
            let q_sq: Q = [0.0, 0.0, s, c];
            let piv = [center[0], center[1], 0.0];
            for p in &mut wpos {
                *p = add(piv, qrot(q_sq, sub(*p, piv)));
            }
            for v in &mut character.mesh.vertices {
                v.position = add(piv, qrot(q_sq, sub(v.position, piv)));
                v.normal = qrot(q_sq, v.normal);
            }
        }
    }

    // Torso height thresholds from donor bind skeleton (needed for crisp
    // head/neck/chest/spine segmentation).
    let z_pel = dg[b_pelvis].t[2];
    let z_sp = dg[b_spine].t[2];
    let z_sp1 = dg[b_spine1].t[2];
    let z_sp2 = dg[b_spine2].t[2];
    let z_nck = dg[b_neck].t[2];

    // 6. PS2 UT99 artist-calibrated region segmentation (`ut_ps2_male.PSK` &
    //    `ut_ps2_fem_soldier.PSK` reference: Head >= 0.87 H, Spine2 0.74..0.87 H,
    //    Spine1 0.64..0.74 H, Pelvis 0.51..0.64 H, Arms outside |lat| >= 0.12 H
    //    below armpit competing by segment distance against torso & legs so
    //    hips/buttocks NEVER get pulled onto forearm/hand bones!).
    const REG_CORE: usize = 0;
    const REG_HEAD: usize = 1;
    const REG_LARM: usize = 2;
    const REG_RARM: usize = 3;
    const REG_LLEG: usize = 4;
    const REG_RLEG: usize = 5;

    let sh_hw = (0.5 * dot(sub(dg[b_luarm].t, dg[b_ruarm].t), lat_axis).abs()).max(0.11 * h);
    let sh_z_ref = 0.5 * (dg[b_luarm].t[2] + dg[b_ruarm].t[2]);
    let lat_of = |p: V3| -> f32 { dot(sub(p, pel_pos), lat_axis) };

    // PS2 artist lateral cutoffs: in `ut_ps2_male.PSK`, pelvis/spine1 stop at
    // `|lat| <= 0.10 * H` while UpperArm/Forearm/Hand stay at `|lat| >= 0.12 * H`.
    let arm_high_cut = (0.105 * h).max(0.76 * sh_hw);
    let arm_low_cut = (0.122 * h).max(0.95 * sh_hw);

    let reachable_arm = |side: f32| -> HashSet<usize> {
        let armpit_z = sh_z_ref - 0.08 * h;
        let fwd_axis = [lat_axis[1], -lat_axis[0], 0.0];
        let mut cand = HashSet::new();
        for (u, &p) in wpos.iter().enumerate() {
            // PS2 UT99 hands never drop below 0.41 H and never enter Head (>= z_nck - 1).
            if p[2] < z0 + 0.41 * h || p[2] >= z_nck - 1.0 {
                continue;
            }
            let lat_s = lat_of(p) * side;
            let fwd_d = dot(sub(p, pel_pos), fwd_axis).abs();
            let cut = if p[2] >= armpit_z {
                arm_high_cut
            } else {
                arm_low_cut
            };
            // Include forward-extended fingertips (e.g. Wave[0] right hand at
            // |lat| = 0.11*H, |fwd| = 0.15*H) without touching hips/pelvis.
            if lat_s > cut || (lat_s > 0.72 * cut && fwd_d > 0.11 * h) {
                cand.insert(u);
            }
        }
        let mut reached = HashSet::new();
        let mut q = VecDeque::new();
        for &u in &cand {
            if wpos[u][2] >= sh_z_ref - 0.14 * h {
                reached.insert(u);
                q.push_back(u);
            }
        }
        while let Some(u) = q.pop_front() {
            for &(nb, _) in &adj[u] {
                if cand.contains(&nb) && reached.insert(nb) {
                    q.push_back(nb);
                }
            }
        }
        reached
    };

    let arm_reach_l = reachable_arm(1.0);
    let arm_reach_r = reachable_arm(-1.0);
    let use_lat_arms = arm_reach_l.len() >= 8 && arm_reach_r.len() >= 8;

    let seg_dist = |p: V3, a: V3, b: V3| -> f32 {
        let ab = sub(b, a);
        let l2 = dot(ab, ab).max(1e-5);
        let tc = (dot(sub(p, a), ab) / l2).clamp(0.0, 1.0);
        len(sub(p, add(a, scale(ab, tc))))
    };

    // Estimate rough arm/leg spines for distance competition so no hip/buttock
    // vertex near the lateral threshold ever beats torso/leg distance.
    let rough_arm_seg = |reach: &HashSet<usize>, fallback_sh: V3, fallback_ha: V3| -> (V3, V3) {
        if reach.len() < 4 {
            return (fallback_sh, fallback_ha);
        }
        let mut by_z: Vec<V3> = reach.iter().map(|&u| wpos[u]).collect();
        by_z.sort_by(|a, b| b[2].total_cmp(&a[2]));
        let k = (by_z.len() / 5).max(1);
        let avg = |sl: &[V3]| -> V3 {
            let mut s = [0.0f32; 3];
            for &p in sl {
                s = add(s, p);
            }
            scale(s, 1.0 / sl.len() as f32)
        };
        (avg(&by_z[..k]), avg(&by_z[by_z.len() - k..]))
    };
    let (larm_a, larm_b) = rough_arm_seg(&arm_reach_l, wpos[l_sh_node], wpos[l_arm_path[0]]);
    let (rarm_a, rarm_b) = rough_arm_seg(&arm_reach_r, wpos[r_sh_node], wpos[r_arm_path[0]]);

    let mut region_of = vec![REG_CORE; nw];
    if use_lat_arms {
        for (u, &p) in wpos.iter().enumerate() {
            let lat = lat_of(p);
            if p[2] >= z_nck - 1.5 {
                region_of[u] = REG_HEAD;
                continue;
            }
            let d_torso = seg_dist(p, dg[b_pelvis].t, dg[b_neck].t);
            let mut best = (d_torso, REG_CORE);
            if arm_reach_l.contains(&u) {
                let d = seg_dist(p, larm_a, larm_b);
                if d < best.0 {
                    best = (d, REG_LARM);
                }
            }
            if arm_reach_r.contains(&u) {
                let d = seg_dist(p, rarm_a, rarm_b);
                if d < best.0 {
                    best = (d, REG_RARM);
                }
            }
            if p[2] <= z_pel + 0.01 * h {
                let d_leg = if lat >= 0.0 {
                    seg_dist(p, dg[b_lthigh].t, wpos[l_foot_seed])
                } else {
                    seg_dist(p, dg[b_rthigh].t, wpos[r_foot_seed])
                };
                if (d_leg < best.0)
                    || (p[2] <= z_pel - 0.05 * h && best.1 != REG_LARM && best.1 != REG_RARM)
                {
                    best = (d_leg, if lat >= 0.0 { REG_LLEG } else { REG_RLEG });
                }
            }
            region_of[u] = best.1;
        }
    } else {
        let mut limb_nodes: HashSet<usize> = HashSet::new();
        for path in [&l_arm_path, &r_arm_path, &l_leg_path, &r_leg_path] {
            for &u in path.iter().take(path.len().saturating_sub(1)) {
                limb_nodes.insert(u);
            }
        }
        let mut voronoi_seeds: Vec<(usize, usize)> =
            vec![(chest_seed, REG_CORE), (head_seed, REG_HEAD)];
        for &u in &main_comp {
            if limb_nodes.contains(&u) {
                continue;
            }
            if wpos[u][2] >= z_nck {
                voronoi_seeds.push((u, REG_HEAD));
            } else if d_chest[u] <= 0.24 * h
                && wpos[u][2] >= z_pel - 0.03 * h
                && wpos[u][2] <= z_nck - 2.0
            {
                voronoi_seeds.push((u, REG_CORE));
            }
        }
        for &u in l_arm_path.iter().take(l_arm_path.len().saturating_sub(1)) {
            voronoi_seeds.push((u, REG_LARM));
        }
        for &u in r_arm_path.iter().take(r_arm_path.len().saturating_sub(1)) {
            voronoi_seeds.push((u, REG_RARM));
        }
        for &u in l_leg_path.iter().take(l_leg_path.len().saturating_sub(1)) {
            voronoi_seeds.push((u, REG_LLEG));
        }
        for &u in r_leg_path.iter().take(r_leg_path.len().saturating_sub(1)) {
            voronoi_seeds.push((u, REG_RLEG));
        }
        let (_, vor_reg, _) = multi_source_dijkstra(&adj, &voronoi_seeds);
        region_of = vor_reg;
        for (u, &p) in wpos.iter().enumerate() {
            if p[2] >= z_nck - 1.0 && region_of[u] != REG_LARM && region_of[u] != REG_RARM {
                region_of[u] = REG_HEAD;
            }
        }
    }

    // Strict topological arm-to-leg barrier: any arm vertex sharing a triangle
    // edge with a leg vertex is actually a hip/belt vertex -> reassign to Core
    // (or Leg if below `z_pel - 0.04 H`), guaranteeing 0 arm-to-leg triangles!
    let mut barrier = region_of.clone();
    for u in 0..nw {
        if region_of[u] == REG_LARM || region_of[u] == REG_RARM {
            let touches_leg = adj[u]
                .iter()
                .any(|&(nb, _)| region_of[nb] == REG_LLEG || region_of[nb] == REG_RLEG);
            if touches_leg {
                let lat = lat_of(wpos[u]);
                barrier[u] = if wpos[u][2] <= z_pel - 0.04 * h {
                    if lat >= 0.0 {
                        REG_LLEG
                    } else {
                        REG_RLEG
                    }
                } else {
                    REG_CORE
                };
            }
        }
    }
    region_of = barrier;

    // Connected fingertip cleanup: any Core vertex sticking well in front of
    // the torso (`|fwd| > 0.11 H`) that is topologically attached to an Arm
    // (e.g. Soldier's forward-pointing right hand fingertips in Wave[0]) joins
    // that Arm instead of tearing back to `Bip01 Spine`!
    let fwd_axis = [lat_axis[1], -lat_axis[0], 0.0];
    for _ in 0..3 {
        let mut next_reg = region_of.clone();
        let mut changed = false;
        for u in 0..nw {
            if region_of[u] != REG_CORE {
                continue;
            }
            let fwd_d = dot(sub(wpos[u], pel_pos), fwd_axis).abs();
            if fwd_d <= 0.11 * h || wpos[u][2] < z0 + 0.41 * h || wpos[u][2] >= z_nck - 2.0 {
                continue;
            }
            let arm_nb = adj[u].iter().find_map(|&(nb, _)| {
                let r = region_of[nb];
                (r == REG_LARM || r == REG_RARM).then_some(r)
            });
            if let Some(ar) = arm_nb {
                next_reg[u] = ar;
                changed = true;
            }
        }
        region_of = next_reg;
        if !changed {
            break;
        }
    }

    // Single-vertex topological island smoothing (zero stray triangle spikes).
    let mut smoothed = region_of.clone();
    for u in 0..nw {
        if adj[u].len() < 3 {
            continue;
        }
        let first_nb = region_of[adj[u][0].0];
        if first_nb != region_of[u] && adj[u].iter().all(|&(nb, _)| region_of[nb] == first_nb) {
            smoothed[u] = first_nb;
        }
    }
    region_of = smoothed;

    // 7. Extract UT99's true joint centers `J_ut99[b]` directly from the
    //    UNTOUCHED `Wave[0]` mesh and fit all 26 UT2004 Biped bind orientations!
    let extract_limb = |reg: usize, root_ref: V3, fallback_a: V3, fallback_b: V3| -> (V3, V3, V3) {
        let mut pts_l: Vec<(f32, V3)> = (0..nw)
            .filter(|&u| region_of[u] == reg)
            .map(|u| (len(sub(wpos[u], root_ref)), wpos[u]))
            .collect();
        if pts_l.len() < 6 {
            let mid = scale(add(fallback_a, fallback_b), 0.5);
            return (fallback_a, mid, fallback_b);
        }
        pts_l.sort_by(|a, b| a.0.total_cmp(&b.0));
        let avg_slice = |lo_f: f32, hi_f: f32| -> V3 {
            let n = pts_l.len();
            let i0 = ((n as f32 * lo_f) as usize).min(n - 1);
            let i1 = ((n as f32 * hi_f).ceil() as usize).clamp(i0 + 1, n);
            let mut s = [0.0f32; 3];
            for &(_, p) in &pts_l[i0..i1] {
                s = add(s, p);
            }
            scale(s, 1.0 / (i1 - i0) as f32)
        };
        (
            avg_slice(0.0, 0.22),
            avg_slice(0.42, 0.62),
            avg_slice(0.84, 1.0),
        )
    };

    let (u_lsh, u_lel, u_lha) = extract_limb(
        REG_LARM,
        dg[b_luarm].t,
        wpos[l_sh_node],
        wpos[l_arm_path[0]],
    );
    let (u_rsh, u_rel, u_rha) = extract_limb(
        REG_RARM,
        dg[b_ruarm].t,
        wpos[r_sh_node],
        wpos[r_arm_path[0]],
    );
    let (u_lhip, u_lkn, u_lft) = extract_limb(
        REG_LLEG,
        dg[b_lthigh].t,
        wpos[l_hip_node],
        wpos[l_leg_path[0]],
    );
    let (u_rhip, u_rkn, u_rft) = extract_limb(
        REG_RLEG,
        dg[b_rthigh].t,
        wpos[r_hip_node],
        wpos[r_leg_path[0]],
    );

    // Build fitted world joint positions `j_pos[b]` (starting from donor and
    // placing UT99's exact shoulders, elbows, hands, hips, knees, feet).
    let mut j_pos: Vec<V3> = dg.iter().map(|xf| xf.t).collect();
    j_pos[b_luarm] = u_lsh;
    j_pos[b_lfarm] = u_lel;
    j_pos[b_lhand] = u_lha;
    j_pos[b_ruarm] = u_rsh;
    j_pos[b_rfarm] = u_rel;
    j_pos[b_rhand] = u_rha;
    j_pos[b_lthigh] = [u_lhip[0], u_lhip[1], dg[b_lthigh].t[2]];
    j_pos[b_lcalf] = [u_lkn[0], u_lkn[1], dg[b_lcalf].t[2]];
    j_pos[b_lfoot] = [u_lft[0], u_lft[1], dg[b_lfoot].t[2]];
    j_pos[b_rthigh] = [u_rhip[0], u_rhip[1], dg[b_rthigh].t[2]];
    j_pos[b_rcalf] = [u_rkn[0], u_rkn[1], dg[b_rcalf].t[2]];
    j_pos[b_rfoot] = [u_rft[0], u_rft[1], dg[b_rfoot].t[2]];

    if let Some(fi) = b_lfing {
        let dir = normalize(sub(u_lha, u_lel)).unwrap_or([0.0, 0.0, -1.0]);
        let flen = len(sub(dg[fi].t, dg[b_lhand].t)).max(6.0);
        j_pos[fi] = add(j_pos[b_lhand], scale(dir, flen));
    }
    if let Some(fi) = b_rfing {
        let dir = normalize(sub(u_rha, u_rel)).unwrap_or([0.0, 0.0, -1.0]);
        let flen = len(sub(dg[fi].t, dg[b_rhand].t)).max(6.0);
        j_pos[fi] = add(j_pos[b_rhand], scale(dir, flen));
    }
    if let Some(ti) = b_ltoe {
        j_pos[ti] = add(j_pos[b_lfoot], sub(dg[ti].t, dg[b_lfoot].t));
    }
    if let Some(ti) = b_rtoe {
        j_pos[ti] = add(j_pos[b_rfoot], sub(dg[ti].t, dg[b_rfoot].t));
    }

    // Build fitted world bind orientations `w_bind[b]`: turn each limb bone's
    // stock bind orientation so its primary child axis points directly along
    // UT99's `Wave[0]` limb! Spine, Pelvis, Clavicles, Neck, Head stay aligned
    // to stock UT2004 bind axes.
    let mut w_bind: Vec<Q> = dg.iter().map(|xf| xf.q).collect();
    let align_bone_dir = |w_b: &mut [Q], b: usize, child: usize| {
        let s_vec = sub(dg[child].t, dg[b].t);
        let u_vec = sub(j_pos[child], j_pos[b]);
        if len(s_vec) > 1e-3 && len(u_vec) > 1e-3 {
            w_b[b] = qnorm(qmul(qswing(s_vec, u_vec), dg[b].q));
        }
    };
    align_bone_dir(&mut w_bind, b_luarm, b_lfarm);
    align_bone_dir(&mut w_bind, b_lfarm, b_lhand);
    if let Some(fi) = b_lfing {
        align_bone_dir(&mut w_bind, b_lhand, fi);
        w_bind[fi] = w_bind[b_lhand];
    } else {
        w_bind[b_lhand] = w_bind[b_lfarm];
    }
    align_bone_dir(&mut w_bind, b_ruarm, b_rfarm);
    align_bone_dir(&mut w_bind, b_rfarm, b_rhand);
    if let Some(fi) = b_rfing {
        align_bone_dir(&mut w_bind, b_rhand, fi);
        w_bind[fi] = w_bind[b_rhand];
    } else {
        w_bind[b_rhand] = w_bind[b_rfarm];
    }
    align_bone_dir(&mut w_bind, b_lthigh, b_lcalf);
    align_bone_dir(&mut w_bind, b_lcalf, b_lfoot);
    align_bone_dir(&mut w_bind, b_rthigh, b_rcalf);
    align_bone_dir(&mut w_bind, b_rcalf, b_rfoot);

    let mut fitted_skel = donor_skeleton.clone();
    let fitted_set: HashSet<usize> = [
        b_luarm, b_lfarm, b_lhand, b_ruarm, b_rfarm, b_rhand, b_lthigh, b_lcalf, b_lfoot, b_rthigh,
        b_rcalf, b_rfoot,
    ]
    .into_iter()
    .chain(b_lfing)
    .chain(b_rfing)
    .chain(b_ltoe)
    .chain(b_rtoe)
    .collect();

    for i in 0..n_bones {
        if i == 0 {
            fitted_skel.bones[0].bind_translation = j_pos[0];
            fitted_skel.bones[0].bind_rotation = w_bind[0];
            continue;
        }
        let p = donor_rig.parents[i].max(0) as usize;
        if !fitted_set.contains(&i) {
            // Preserve stock local `(pos, quat)` for Bone_weapon & minor sockets!
            w_bind[i] = qnorm(qmul(
                w_bind[p],
                qconj(donor_skeleton.bones[i].bind_rotation),
            ));
            j_pos[i] = add(
                j_pos[p],
                qrot(w_bind[p], donor_skeleton.bones[i].bind_translation),
            );
            continue;
        }
        let local_pos = qrot(qconj(w_bind[p]), sub(j_pos[i], j_pos[p]));
        let local_fk_q = qnorm(qmul(qconj(w_bind[p]), w_bind[i]));
        let local_ue2_q = qconj(local_fk_q);
        fitted_skel.bones[i].bind_translation = local_pos;
        fitted_skel.bones[i].bind_rotation = local_ue2_q;
    }

    // 8. Skin the UNTOUCHED `Wave[0]` mesh onto `j_pos` with deterministic
    //    smoothstep parent-child capsule weights (`<= 2` adjacent bones,
    //    ZERO cross-limb bleed, ZERO vertex distortion!).
    let smoothstep = |e0: f32, e1: f32, x: f32| -> f32 {
        let t = ((x - e0) / (e1 - e0).max(1e-5)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let blend2 = |b0: usize, b1: usize, t: f32, edge_lo: f32, edge_hi: f32| -> Vec<(usize, f32)> {
        let a = smoothstep(edge_lo, edge_hi, t);
        if a <= 0.02 {
            vec![(b0, 1.0)]
        } else if a >= 0.98 {
            vec![(b1, 1.0)]
        } else {
            vec![(b0, 1.0 - a), (b1, a)]
        }
    };
    let seg_proj = |p: V3, a: V3, b: V3| -> (f32, f32) {
        let ab = sub(b, a);
        let l2 = dot(ab, ab).max(1e-5);
        let t_raw = dot(sub(p, a), ab) / l2;
        let tc = t_raw.clamp(0.0, 1.0);
        let d = len(sub(p, add(a, scale(ab, tc))));
        (t_raw, d)
    };
    let _ = (b_lclav, b_rclav);

    let mut weighted = 0usize;
    for (vi, v) in character.mesh.vertices.iter_mut().enumerate() {
        let wi = weld_of[vi];
        let reg = region_of[wi];
        let p = v.position;
        let lat_abs = lat_of(p).abs();

        let weights: Vec<(usize, f32)> = match reg {
            REG_HEAD => {
                // Entire head above `z_nck + 3.0` is 100% rigid `Bip01 Head`!
                blend2(b_neck, b_head, p[2], z_nck - 1.5, z_nck + 3.0)
            }
            REG_LARM | REG_RARM => {
                let (b_up, b_lo, b_ha) = if reg == REG_LARM {
                    (b_luarm, b_lfarm, b_lhand)
                } else {
                    (b_ruarm, b_rfarm, b_rhand)
                };
                let (t1, d1) = seg_proj(p, j_pos[b_up], j_pos[b_lo]);
                let (t2, d2) = seg_proj(p, j_pos[b_lo], j_pos[b_ha]);
                let u_param = if d1 <= d2 {
                    t1.clamp(0.0, 1.0)
                } else {
                    1.0 + t2.clamp(0.0, 1.15)
                };
                if lat_abs < 1.02 * sh_hw && p[2] > j_pos[b_up][2] - 0.08 * h && u_param < 0.45 {
                    blend2(b_spine2, b_up, lat_abs, 0.72 * sh_hw, 1.02 * sh_hw)
                } else if u_param < 0.78 {
                    vec![(b_up, 1.0)]
                } else if u_param < 1.22 {
                    blend2(b_up, b_lo, u_param, 0.78, 1.22)
                } else if u_param < 1.75 {
                    vec![(b_lo, 1.0)]
                } else {
                    blend2(b_lo, b_ha, u_param, 1.75, 2.02)
                }
            }
            REG_LLEG | REG_RLEG => {
                let (b_th, b_ca, b_ft) = if reg == REG_LLEG {
                    (b_lthigh, b_lcalf, b_lfoot)
                } else {
                    (b_rthigh, b_rcalf, b_rfoot)
                };
                let z_th = j_pos[b_th][2];
                let z_kn = j_pos[b_ca][2];
                let z_an = j_pos[b_ft][2];
                if p[2] >= z_th - 0.04 * h {
                    blend2(b_th, b_pelvis, p[2], z_th - 0.04 * h, z_th + 0.02 * h)
                } else if p[2] >= z_kn - 2.5 {
                    blend2(b_ca, b_th, p[2], z_kn - 2.5, z_kn + 2.5)
                } else if p[2] >= z_an - 1.5 {
                    blend2(b_ft, b_ca, p[2], z_an - 1.5, z_an + 2.0)
                } else {
                    vec![(b_ft, 1.0)]
                }
            }
            _ => {
                // Core torso: smoothstep Pelvis -> Spine -> Spine1 -> Spine2
                // (`Pelvis` owns the entire waist/belt/hips ring!).
                if p[2] <= z_pel + 4.0 {
                    vec![(b_pelvis, 1.0)]
                } else if p[2] <= z_sp + 4.0 {
                    blend2(b_pelvis, b_spine, p[2], z_pel + 4.0, z_sp + 4.0)
                } else if p[2] <= z_sp1 + 4.0 {
                    blend2(b_spine, b_spine1, p[2], z_sp + 4.0, z_sp1 + 4.0)
                } else if p[2] <= z_sp2 + 4.0 {
                    blend2(b_spine1, b_spine2, p[2], z_sp1 + 4.0, z_sp2 + 4.0)
                } else {
                    vec![(b_spine2, 1.0)]
                }
            }
        };

        let sum: f32 = weights.iter().map(|&(_, w)| w).sum();
        v.influences = weights
            .into_iter()
            .filter(|&(_, w)| w > 1e-4)
            .map(|(b, w)| IrInfluence {
                bone: b as u32,
                weight: w / sum.max(1e-6),
            })
            .collect();
        weighted += 1;
    }

    // 9. Retarget all stock UT2004 `BipedMaleA`/`BipedFemaleA` sequences onto
    //    the fitted UT99 skeleton: keeping stock's EXACT per-bone local
    //    rotations & times while substituting UT99's own fitted bone lengths
    //    (`bind_translation`) preserves 100% of UT2004's original timing, loop
    //    seams, and RunF stride speed (`~440..460 UU/s`)!
    let mut retargeted_anims: Vec<IrAnimSequence> = Vec::with_capacity(donor_anims.len());
    for seq in donor_anims {
        let mut tracks: Vec<IrBoneTrack> = Vec::with_capacity(seq.tracks.len());
        for tr in &seq.tracks {
            let b = tr.bone;
            if b >= n_bones {
                continue;
            }
            let translations: Vec<V3> = if b == 0 || b == b_pelvis {
                tr.translations.clone()
            } else {
                vec![fitted_skel.bones[b].bind_translation; tr.translations.len()]
            };
            tracks.push(IrBoneTrack {
                bone: b,
                times: tr.times.clone(),
                translations,
                rotations: tr.rotations.clone(),
            });
        }
        retargeted_anims.push(IrAnimSequence {
            name: seq.name.clone(),
            num_frames: seq.num_frames,
            rate: seq.rate,
            tracks,
            notifies: seq.notifies.clone(),
        });
    }

    Some((weighted, fitted_skel, retargeted_anims))
}

/// Load Epic's native PS2 UT99 skeletal ActorX `.psk` (+ `.psa` & UT99 `.utx` skins).
fn load_ut99_ps2_psk_source(
    source_path: &Path,
    extra_paths: &[PathBuf],
) -> Result<PortSourceBundle> {
    let data = std::fs::read(source_path)?;
    let stem = source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("UT99PS2")
        .to_string();
    let mesh = crate::assets::psk::read_psk(&stem, &data)?;

    // Locate a matching PS2 `.psa` from `extra_paths` or sibling PS2 archive
    // files (case-insensitive on Linux).
    let mut psa_path: Option<PathBuf> = extra_paths
        .iter()
        .find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("psa")))
        .cloned();
    if psa_path.is_none() {
        if let Some(parent) = source_path.parent() {
            let low = stem.to_ascii_lowercase();
            let candidates: &[&str] = if low.contains("skaarj") {
                &["ut_ps2_skaarj.psa", "ut_ps2_male.psa"]
            } else if low.contains("fem") {
                &["ut_ps2_fem.psa", "tskelfemale2.psa"]
            } else {
                &["ut_ps2_male.psa"]
            };
            if let Ok(rd) = std::fs::read_dir(parent) {
                let entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
                for c in candidates {
                    if let Some(found) = entries.iter().find(|p| {
                        p.is_file()
                            && p.file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|n| n.eq_ignore_ascii_case(c))
                    }) {
                        psa_path = Some(found.clone());
                        break;
                    }
                }
            }
        }
    }

    let mut animations = Vec::new();
    let mut notes = vec![format!(
        "loaded native PS2 UT99 skeletal PSK `{stem}` ({} verts, {} bones, {} slots)",
        mesh.vertices.len(),
        mesh.skeleton.bones.len(),
        mesh.materials.len()
    )];
    if let Some(ref pp) = psa_path {
        let psa_bytes = std::fs::read(pp)?;
        let (_, seqs) = crate::assets::psk::read_psa(&psa_bytes, Some(&mesh.skeleton))?;
        animations = seqs;
        notes.push(format!(
            "attached PS2 UT99 PSA `{}` ({} sequences)",
            pp.file_name().and_then(|s| s.to_str()).unwrap_or("psa"),
            animations.len()
        ));
    }

    let mut character = IrCharacter::new(&stem);
    character.skeleton = mesh.skeleton.clone();
    character.mesh = mesh;
    character.animations = animations;

    let aliased = alias_ut99_ut2004_slots(&mut character.animations);
    if aliased > 0 {
        notes.push(format!(
            "mapped {aliased} UT2004 core animation slot(s) from PS2 UT99 sequences"
        ));
    }

    let mut closure = crate::ir::CharacterClosure::new(
        CharacterSource::Ue1Package {
            path: source_path.display().to_string(),
            package_name: stem.clone(),
            object_name: Some(stem.clone()),
        },
        character,
    );

    // Trim trailing unused PSK material slots (e.g. PS2 `MATT0000` has 5
    // entries where entries 0 & 1 both reference texture_index 0 -> 4 slots).
    let used_slots: usize = closure
        .character
        .mesh
        .sections
        .iter()
        .map(|s| (s.material_index.max(0) as usize) + 1)
        .max()
        .unwrap_or(1);
    if closure.character.mesh.materials.len() > used_slots {
        closure.character.mesh.materials.truncate(used_slots);
    }

    // Resolve UT99 4-slot skins (`<base>1`, `<base>2`, `<base>3`, `<base>4*`)
    // from any `.utx` package passed via `--skins` (case-insensitive fallback on Linux).
    let n_slots = closure.character.mesh.materials.len().max(1);
    closure.textures = vec![None; n_slots];
    closure.materials = vec![None; n_slots];
    for p in extra_paths {
        if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("utx")) {
            continue;
        }
        let resolved_p = if p.is_file() {
            p.clone()
        } else if let (Some(parent), Some(fname)) =
            (p.parent(), p.file_name().and_then(|s| s.to_str()))
        {
            std::fs::read_dir(parent)
                .ok()
                .and_then(|rd| {
                    rd.flatten().find_map(|ent| {
                        ent.file_name()
                            .to_str()
                            .is_some_and(|n| n.eq_ignore_ascii_case(fname))
                            .then(|| ent.path())
                    })
                })
                .unwrap_or_else(|| p.clone())
        } else {
            p.clone()
        };
        let Ok(bytes) = std::fs::read(&resolved_p) else {
            continue;
        };
        let Ok(pkg) = Package::parse(&bytes) else {
            continue;
        };
        // Find the first 4-part UT99 skin prefix (`<base>1`..`<base>4*`, e.g. `blkt`).
        let mut tex_names: Vec<(usize, String)> = pkg
            .exports
            .iter()
            .enumerate()
            .filter(|(_, e)| export_class_name(&pkg, e).eq_ignore_ascii_case("Texture"))
            .map(|(i, e)| (i, e.object_name.clone()))
            .collect();
        tex_names.sort_by(|a, b| a.1.cmp(&b.1));
        let base_opt = tex_names.iter().find_map(|(_, nm)| {
            let low = nm.to_ascii_lowercase();
            let base = low.strip_suffix('1')?;
            if base.len() < 3 || base.contains('_') {
                return None;
            }
            let has2 = tex_names
                .iter()
                .any(|(_, x)| x.eq_ignore_ascii_case(&format!("{base}2")));
            let has3 = tex_names
                .iter()
                .any(|(_, x)| x.eq_ignore_ascii_case(&format!("{base}3")));
            let has4 = tex_names
                .iter()
                .any(|(_, x)| x.to_ascii_lowercase().starts_with(&format!("{base}4")));
            (has2 && has3 && has4).then(|| base.to_string())
        });
        if let Some(base) = base_opt {
            for slot in 0..n_slots {
                let target_num = slot + 1;
                let exact = format!("{base}{target_num}");
                let exp_idx = tex_names
                    .iter()
                    .find(|(_, x)| x.eq_ignore_ascii_case(&exact))
                    .or_else(|| {
                        tex_names
                            .iter()
                            .find(|(_, x)| x.to_ascii_lowercase().starts_with(&exact))
                    })
                    .map(|&(i, _)| i);
                if let Some(ei) = exp_idx {
                    if let Ok(tex) =
                        crate::assets::texture::read_texture_export(&pkg, &pkg.exports[ei], &bytes)
                    {
                        let tname = tex.name.clone();
                        let mut mat = crate::ir::material::IrMaterial::new(tname.clone());
                        mat.base_color_map = Some(tname);
                        closure.textures[slot] = Some(tex);
                        closure.materials[slot] = Some(mat);
                    }
                }
            }
            notes.push(format!(
                "applied UT99 skin set `{base}` from `{}`",
                p.file_name().and_then(|s| s.to_str()).unwrap_or("utx")
            ));
            break;
        }
    }

    Ok(PortSourceBundle {
        game: SourceGame::Ut99,
        closure,
        stock_anim_link: None,
        attach_tags: Vec::new(),
        notes,
    })
}

/// Alias UT99 skeletal animation names onto UT2004 `xPawn` core slots.
fn alias_ut99_ut2004_slots(anims: &mut Vec<IrAnimSequence>) -> usize {
    const UT99_SLOTS: &[(&str, &[&str])] = &[
        (
            "Idle_Rest",
            &["StillSmFr", "Breath1L", "Breath1", "Breath2", "Still"],
        ),
        (
            "Idle_Rifle",
            &["StillLgFr", "StillFrRp", "StillSmFr", "Breath1L", "Still"],
        ),
        (
            "Idle_Biggun",
            &["StillLgFr", "StillFrRp", "StillSmFr", "Breath1L", "Still"],
        ),
        (
            "Idle_Chat",
            &["Breath1L", "Breath1", "Breath2", "StillSmFr"],
        ),
        ("RunF", &["RunLg", "RunLgFr", "RunSm", "RunF"]),
        ("RunB", &["BackRun", "RunLg", "RunB"]),
        ("RunL", &["StrafeL", "RunL", "RunLg"]),
        ("RunR", &["StrafeR", "RunR", "RunLg"]),
        ("WalkF", &["WalkLg", "WalkSm", "Walk"]),
        ("WalkB", &["BackRun", "WalkLg", "Walk"]),
        ("WalkL", &["StrafeL", "WalkLg"]),
        ("WalkR", &["StrafeR", "WalkLg"]),
        ("Crouch", &["DuckWlkL", "DuckWlkS", "Duck", "Crouch"]),
        ("CrouchF", &["DuckWlkL", "DuckWlkS"]),
        ("CrouchB", &["DuckWlkL", "DuckWlkS"]),
        ("CrouchL", &["DuckWlkL", "DuckWlkS"]),
        ("CrouchR", &["DuckWlkL", "DuckWlkS"]),
        ("Jump_Takeoff", &["JumpLgFr", "JumpSmFr", "Jump"]),
        ("Jump_Mid", &["JumpLgFr", "JumpSmFr", "Flip"]),
        ("Jump_Land", &["LandLgFr", "LandSmFr", "Land"]),
        ("DodgeF", &["DodgeF", "Flip", "JumpLgFr"]),
        ("DodgeB", &["DodgeB", "JumpLgFr"]),
        ("DodgeL", &["DodgeL", "StrafeL"]),
        ("DodgeR", &["DodgeR", "StrafeR"]),
        ("SwimF", &["SwimLg", "SwimSm", "TreadLg"]),
        ("SwimB", &["SwimLg", "SwimSm", "TreadLg"]),
        ("SwimL", &["SwimLg", "SwimSm", "TreadLg"]),
        ("SwimR", &["SwimLg", "SwimSm", "TreadLg"]),
        ("Swim_Tread", &["TreadLg", "TreadSm", "SwimLg"]),
        ("gesture_taunt01", &["Taunt1", "Victory1", "Wave"]),
        ("gesture_taunt02", &["Victory1", "Thrust", "Taunt1"]),
        ("gesture_cheer", &["Victory1", "Wave", "Taunt1"]),
        ("gesture_point", &["Wave", "Thrust", "Taunt1"]),
        ("gesture_beckon", &["Wave", "Taunt1"]),
        ("gesture_halt", &["Wave", "Taunt1"]),
    ];

    let existing: HashSet<String> = anims.iter().map(|a| a.name.to_ascii_lowercase()).collect();
    let mut to_add = Vec::new();
    for &(slot, pats) in UT99_SLOTS {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::IrVertex;

    #[test]
    fn procedural_skinning_separates_left_right_and_normalizes_weights() {
        let skel = procedural_ut2004_biped();
        let mut ch = IrCharacter::new("UT99Dummy");
        // Left hand, right hand, left foot, right foot, head, left forearm midpoint.
        let pts = [
            [0.0, -42.0, 73.0],
            [0.0, 42.0, 73.0],
            [0.0, -7.0, 4.0],
            [0.0, 7.0, 4.0],
            [0.0, 0.0, 86.0],
            [0.0, -34.0, 73.5],
        ];
        assert_eq!(
            classify_deform_bone("Bip01 L Forearm"),
            Some(LimbZone::LeftArm)
        );
        assert_eq!(classify_deform_bone("Bip01 R Ear"), None);
        for p in pts {
            ch.mesh.vertices.push(IrVertex::new(p, [0.0, 0.0]));
        }
        let n = skin_vertex_mesh_to_skeleton(&mut ch, &skel);
        assert_eq!(n, 6);
        for v in &ch.mesh.vertices {
            assert!(!v.influences.is_empty() && v.influences.len() <= 4);
            let sum: f32 = v.influences.iter().map(|i| i.weight).sum();
            assert!((sum - 1.0).abs() < 1e-4, "weights must sum to 1: {sum}");
        }
        // Left hand vertex must bind primarily to a left arm bone.
        let l_bone = &skel.bones[ch.mesh.vertices[0].influences[0].bone as usize].name;
        assert!(l_bone.contains(" L "), "expected left bone, got {l_bone}");
        // Right foot vertex must bind primarily to a right leg bone.
        let rf_bone = &skel.bones[ch.mesh.vertices[3].influences[0].bone as usize].name;
        assert!(
            rf_bone.contains(" R "),
            "expected right bone, got {rf_bone}"
        );
        // Head vertex must bind primarily to Head/Neck.
        let h_bone = &skel.bones[ch.mesh.vertices[4].influences[0].bone as usize].name;
        assert!(
            h_bone.contains("Head") || h_bone.contains("Neck"),
            "expected head bone, got {h_bone}"
        );
        // Forearm vertex must bind to `Bip01 L Forearm` (regression guard: "ear" must not filter "forearm").
        let fa_bone = &skel.bones[ch.mesh.vertices[5].influences[0].bone as usize].name;
        assert!(
            fa_bone.eq_ignore_ascii_case("Bip01 L Forearm"),
            "expected Bip01 L Forearm, got {fa_bone}"
        );
    }
}
