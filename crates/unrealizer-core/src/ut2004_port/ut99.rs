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

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::assets::common::export_class_name;
use crate::assets::ue2;
use crate::convert::character::{load_ue1_skeletal_closure, load_ue1_vertex_closure};
use crate::error::Result;
use crate::games::ut2004::AnimationLink;
use crate::ir::closure::CharacterSource;
use crate::ir::mesh::LegacyMeshPlacement;
use crate::ir::{IrAnimSequence, IrBone, IrCharacter, IrInfluence, IrSkeleton};
use crate::package::Package;

use super::adapters::{PortSourceBundle, SourceGame};
use super::pose::{
    bounds, dot, floor_z, len, qconj, qrot, rotator_quat, scale, sub, Rig, Q_IDENTITY, V3,
};

/// Load a UT99 / UE1 character (either skeletal or vertex-animated) into a
/// UT2004-ready [`PortSourceBundle`].
pub fn load_ut99_source(
    source_path: &Path,
    mesh_name: Option<&str>,
    extra_paths: &[PathBuf],
    ut2004_root: Option<&Path>,
) -> Result<PortSourceBundle> {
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

    // Vertex-animated UE1 character (`LodMesh` / `Mesh`): extract neutral standing
    // frame, align to stock UT2004 donor skeleton, and auto-skin by bone segments.
    let mut closure =
        load_ue1_vertex_closure(source, &pkg, &data, mesh_name, &extra_refs, &search_dirs)?;
    let chosen_frame = bake_neutral_standing_frame(&mut closure.character);
    if let Some(ref seq_name) = chosen_frame {
        notes.push(format!(
            "extracted UT99 standing bind pose from vertex sequence `{seq_name}`"
        ));
    }

    let donor = load_donor_ut2004_rig(&closure.character.name, ut2004_root);
    // Match the UT99 standing vertex frame (`StillSmFr`/`StillFrRp` = rifle at
    // chest, `Breath*` = relaxed idle) to the donor UT2004 rig's corresponding
    // pose so arms/shoulders align and skin onto the exact posed donor bones
    // before inverse-skinning back into UT2004's T-pose bind space.
    let match_anim_name = match chosen_frame.as_deref() {
        Some(s) if s.to_ascii_lowercase().contains("breath") => "Idle_Rest",
        _ => "Idle_Rifle",
    };
    let match_seq = donor
        .anims
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(match_anim_name));
    let align_pts: Vec<V3> = match (&donor.mesh, match_seq) {
        (Some(dmesh), Some(seq)) => {
            let drig = Rig::with_placement(dmesh, None);
            let dg = drig.globals_at(Some(seq), 0.0);
            drig.skin_pawn(&dg, 1)
        }
        _ => donor.bind_pts.clone(),
    };
    align_vertex_mesh_to_donor(&mut closure.character, &align_pts, donor.placement.as_ref());
    let weighted = skin_vertex_mesh_to_pose(&mut closure.character, &donor.skeleton, match_seq);

    closure.character.skeleton = donor.skeleton;
    closure.character.sync_mesh_skeleton();
    closure.character.animations = donor.anims;
    closure.character.mesh.legacy_placement = donor.placement;

    notes.push(format!(
        "auto-rigged UT99 vertex mesh ({weighted} vertices) onto {} skeleton",
        donor.label
    ));

    Ok(PortSourceBundle {
        game: SourceGame::Ut99,
        closure,
        attach_tags: Vec::new(),
        stock_anim_link: donor.anim_link,
        notes,
    })
}

/// Apply the cleanest upright standing vertex frame (e.g. `StillSmFr`,
/// `StillFrRp`, `Still`, `Breath`, `Walk`) onto the base vertex array and drop
/// vertex morph targets so the mesh exports as a clean skeletal `.psk`.
fn bake_neutral_standing_frame(character: &mut IrCharacter) -> Option<String> {
    // Prefer relaxed standing poses (`Breath1`/`Breath2`/`Breath`/`Still`) where
    // arms sit cleanly away from the chest before rifle-at-chest `StillSmFr`.
    const PREFERRED: &[&str] = &[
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
    mesh: Option<crate::ir::IrSkeletalMesh>,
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
                        mesh: Some(ch.mesh),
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
        mesh: None,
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

/// Alias UT99 skeletal animation names onto UT2004 `xPawn` core slots.
fn alias_ut99_ut2004_slots(anims: &mut Vec<IrAnimSequence>) -> usize {
    const UT99_SLOTS: &[(&str, &[&str])] = &[
        ("Idle_Rest", &["StillSmFr", "Breath1", "Breath2", "Still"]),
        ("Idle_Rifle", &["StillFrRp", "StillSmFr", "Still"]),
        ("Idle_Biggun", &["StillFrRp", "StillSmFr", "Still"]),
        ("RunF", &["RunLg", "RunSm", "RunF"]),
        ("RunB", &["BackRun", "RunLg", "RunB"]),
        ("RunL", &["StrafeL", "RunL", "RunLg"]),
        ("RunR", &["StrafeR", "RunR", "RunLg"]),
        ("WalkF", &["WalkLg", "WalkSm", "Walk"]),
        ("WalkB", &["BackRun", "WalkLg", "Walk"]),
        ("WalkL", &["StrafeL", "WalkLg"]),
        ("WalkR", &["StrafeR", "WalkLg"]),
        ("Crouch", &["DuckWlkL", "Duck", "Crouch"]),
        ("CrouchF", &["DuckWlkL", "DuckWlkS"]),
        ("Jump_Takeoff", &["JumpLgFr", "JumpSmFr", "Jump"]),
        ("Jump_Mid", &["JumpLgFr", "JumpSmFr", "Flip"]),
        ("Jump_Land", &["LandLgFr", "LandSmFr", "Land"]),
        ("DodgeF", &["DodgeF", "Flip", "JumpLgFr"]),
        ("DodgeB", &["DodgeB", "JumpLgFr"]),
        ("DodgeL", &["DodgeL", "StrafeL"]),
        ("DodgeR", &["DodgeR", "StrafeR"]),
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
