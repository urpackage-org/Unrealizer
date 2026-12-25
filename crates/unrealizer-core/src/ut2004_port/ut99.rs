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
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, VecDeque};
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
    load_ut99_source_with(source_path, mesh_name, extra_paths, ut2004_root, false)
}

/// [`load_ut99_source`] with a choice of animation source for UT99 PC
/// vertex characters that have an Epic PS2 counterpart. By default every
/// bone pose is solved from the PC vertex frames onto the PS2 skeleton and
/// weights, so the port plays the PC animation. `ps2_clips` plays Epic's
/// PS2 animations instead; those are different moves (about a fifth of the
/// body height off the PC ones on average).
pub fn load_ut99_source_with(
    source_path: &Path,
    mesh_name: Option<&str>,
    extra_paths: &[PathBuf],
    ut2004_root: Option<&Path>,
    ps2_clips: bool,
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
    if let Some(parent) = std::path::absolute(source_path)?.parent() {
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

    // Vertex-animated UE1 character (`LodMesh` / `Mesh`):
    // 1) First, if Epic's matching PS2 UT99 skeletal reference (`.psk` + `.psa`)
    //    is available (passed via `--anim-pkg` or auto-discovered), pose the PS2
    //    mesh at a shared UT99 animation frame, transfer Epic's artist-authored
    //    PS2 bone weights via slot + UV + posed-3D matching, inverse-skin
    //    (`LBS^-1`) the PC vertices into PS2's clean A-pose bind pose, and attach
    //    all authentic PS2 UT99 skeletal animations directly onto the PC mesh!
    // 2) Otherwise fall back to standalone PS2-calibrated Biped fitting.
    let mut closure =
        load_ue1_vertex_closure(source, &pkg, &data, mesh_name, &extra_refs, &search_dirs)?;

    if let Some((psk_path, psa_path)) =
        find_ps2_reference_pair(&closure.character.name, source_path, extra_paths)
    {
        if !ps2_clips {
            if let Some(note) = bake_pc_moves_onto_ps2_rig(&mut closure.character, &psk_path) {
                notes.push(note);
                let aliased = alias_ut99_ut2004_slots(&mut closure.character.animations);
                if aliased > 0 {
                    notes.push(format!(
                        "mapped {aliased} UT2004 core animation slot(s) from UT99 PC sequences"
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
        }
        if let Some(note) =
            transfer_ps2_rig_to_pc_ut99(&mut closure.character, &psk_path, &psa_path)
        {
            notes.push(note);
            let aliased = alias_ut99_ut2004_slots(&mut closure.character.animations);
            if aliased > 0 {
                notes.push(format!(
                    "mapped {aliased} UT2004 core animation slot(s) from PS2 UT99 sequences"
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
    }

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

    // Candidates in preference order (one per pattern, no repeats).
    let mut cand_idx: Vec<usize> = Vec::new();
    for pat in PREFERRED {
        let seqs = &character.mesh.morph_sequences;
        let pl = pat.to_ascii_lowercase();
        let found = seqs
            .iter()
            .position(|s| s.name.eq_ignore_ascii_case(pat))
            .or_else(|| {
                seqs.iter()
                    .position(|s| s.name.to_ascii_lowercase().contains(&pl))
            });
        if let Some(i) = found {
            if !cand_idx.contains(&i) {
                cand_idx.push(i);
            }
        }
    }
    // Some UE1 characters (Female1/2) open `Wave` in a deep wide crouch; a
    // later candidate that stands clearly taller and narrower wins.
    let extents: Vec<(f32, f32)> = cand_idx
        .iter()
        .map(|&i| {
            frame_extent(
                &character.mesh,
                character.mesh.morph_sequences[i].start_frame as usize,
            )
        })
        .collect();
    let picked_seq =
        pick_upright_candidate(&extents).map(|k| &character.mesh.morph_sequences[cand_idx[k]]);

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

/// `(height, horizontal spread)` of the vertex frame `frame_idx` (frame 0 is
/// the base vertex array, frame `i` adds `morph_targets[i - 1]`).
fn frame_extent(mesh: &crate::ir::IrSkeletalMesh, frame_idx: usize) -> (f32, f32) {
    let deltas = frame_idx
        .checked_sub(1)
        .and_then(|i| mesh.morph_targets.get(i))
        .map(|mt| &mt.position_deltas)
        .filter(|d| d.len() == mesh.vertices.len());
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for (vi, v) in mesh.vertices.iter().enumerate() {
        for a in 0..3 {
            let p = v.position[a] + deltas.map_or(0.0, |d| d[vi][a]);
            lo[a] = lo[a].min(p);
            hi[a] = hi[a].max(p);
        }
    }
    if lo[0] > hi[0] {
        return (0.0, 0.0);
    }
    (hi[2] - lo[2], (hi[0] - lo[0]) + (hi[1] - lo[1]))
}

/// Index of the candidate to bake. The first is the default; a later one
/// replaces it when at least 7% taller and at most 72% as wide.
fn pick_upright_candidate(extents: &[(f32, f32)]) -> Option<usize> {
    let &(first_h, first_w) = extents.first()?;
    Some(
        extents
            .iter()
            .skip(1)
            .position(|&(h, w)| h >= 1.07 * first_h && w <= 0.72 * first_w)
            .map_or(0, |k| k + 1),
    )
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
    // Ordered maps and sets: equal vertices must tie the same way every run.
    let mut edge_sets: Vec<BTreeMap<usize, f32>> = vec![BTreeMap::new(); nw];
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
    // Multi-part meshes (armor/horn/hoof pieces such as `TCowMesh`) are
    // accepted; only shattered soup is rejected.
    if main_comp.len() < nw / 4 {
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
    // Every island is bridged onto the main body above, so all vertices take
    // part in head / foot / arm tracing.
    let all_verts: Vec<usize> = (0..nw).collect();
    let head_seed = *all_verts
        .iter()
        .max_by(|&&a, &&b| wpos[a][2].total_cmp(&wpos[b][2]))?;

    let low_verts: Vec<usize> = all_verts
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

    let arm_cands: Vec<usize> = all_verts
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

    let quadruped_barrel = is_quadruped_barrel(&wpos, lo, hi, z0, h);

    // 5. Square up combat-stance yaw skew BEFORE region segmentation & unfolding!
    //    UT99 idle frames (`Breath1`, `StillSmFr`) often turn the soldier ~35 deg
    //    sideways (right shoulder/foot forward, left shoulder/foot back). Rotating
    //    the mesh around its XY center so `L_Shoulder - R_Shoulder` aligns with
    //    donor `lat_axis` puts BOTH shoulders and BOTH legs square on UT2004's rig.
    if !quadruped_barrel {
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

    let reachable_arm = |side: f32| -> BTreeSet<usize> {
        let armpit_z = sh_z_ref - 0.08 * h;
        let fwd_axis = [lat_axis[1], -lat_axis[0], 0.0];
        let mut cand = BTreeSet::new();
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
        let mut reached = BTreeSet::new();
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
        // Four-armed meshes (UT99 `tnalimesh`): drop the lower arm pair so
        // the shoulder/elbow/hand chain follows the upper arms only.
        let profile: Vec<(f32, f32)> = reached
            .iter()
            .map(|&u| (wpos[u][2], lat_of(wpos[u]) * side))
            .collect();
        if let Some(cut_z) = lower_arm_pair_cut(&profile, h) {
            reached.retain(|&u| wpos[u][2] >= cut_z);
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
    let rough_arm_seg = |reach: &BTreeSet<usize>, fallback_sh: V3, fallback_ha: V3| -> (V3, V3) {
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
    if quadruped_barrel {
        // Horizontal quadruped barrel (UT99 `TCowMesh`): keep the entire
        // barrel belly, flanks, head, and back cannon on `REG_CORE` so thigh/arm
        // swings never tear diagonal belly polygons; only the 4 hooves & shins
        // below the belly (`z < z0 + 0.19 H`) follow Left/Right leg articulation.
        for (u, &p) in wpos.iter().enumerate() {
            let lat = lat_of(p);
            if p[2] < z0 + 0.19 * h && lat.abs() <= 0.30 * h {
                region_of[u] = if lat >= 0.0 { REG_LLEG } else { REG_RLEG };
            }
        }
    } else if use_lat_arms {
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
    if !quadruped_barrel {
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
    }

    // Build fitted world bind orientations `w_bind[b]`: turn each limb bone's
    // stock bind orientation so its primary child axis points directly along
    // UT99's `Wave[0]` limb! Spine, Pelvis, Clavicles, Neck, Head stay aligned
    // to stock UT2004 bind axes.
    let mut w_bind: Vec<Q> = dg.iter().map(|xf| xf.q).collect();
    if !quadruped_barrel {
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
    }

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
            w_bind[i] = qnorm(qmul(w_bind[p], donor_skeleton.bones[i].bind_rotation));
            j_pos[i] = add(
                j_pos[p],
                qrot(w_bind[p], donor_skeleton.bones[i].bind_translation),
            );
            continue;
        }
        let local_pos = qrot(qconj(w_bind[p]), sub(j_pos[i], j_pos[p]));
        let local_fk_q = qnorm(qmul(qconj(w_bind[p]), w_bind[i]));
        fitted_skel.bones[i].bind_translation = local_pos;
        fitted_skel.bones[i].bind_rotation = local_fk_q;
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
                if quadruped_barrel {
                    if p[2] < z0 + 0.08 * h {
                        blend2(b_ft, b_ca, p[2], z0 + 0.05 * h, z0 + 0.09 * h)
                    } else {
                        blend2(b_ca, b_pelvis, p[2], z0 + 0.09 * h, z0 + 0.19 * h)
                    }
                } else {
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
            }
            _ => {
                if quadruped_barrel {
                    vec![(b_pelvis, 1.0)]
                } else if p[2] <= z_pel + 4.0 {
                    // Core torso: smoothstep Pelvis -> Spine -> Spine1 -> Spine2
                    // (`Pelvis` owns the entire waist/belt/hips ring!).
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
                scales: Vec::new(),
            });
        }
        retargeted_anims.push(IrAnimSequence {
            name: seq.name.clone(),
            num_frames: seq.num_frames,
            rate: seq.rate,
            tracks,
            notifies: seq.notifies.clone(),
            curves: Vec::new(),
        });
    }

    Some((weighted, fitted_skel, retargeted_anims))
}

/// Rig a PC UT99 vertex character with Epic's matching PS2 skeleton and
/// weights, then solve every bone pose of every PC frame from the PC vertex
/// animation (`HighFidelity` bake). The port then plays the PC moves, not
/// the PS2 ones. Returns `None` when the bake fails, so the caller can fall
/// back to the PS2 clip transfer.
fn bake_pc_moves_onto_ps2_rig(character: &mut IrCharacter, psk_path: &Path) -> Option<String> {
    use crate::convert::vertex_to_skeletal::{
        bake_character_with_reference_rig, SkeletalBakePreset, VertexToSkeletalOptions,
    };
    if character.mesh.morph_sequences.is_empty() {
        return None;
    }
    let psk_bytes = std::fs::read(psk_path).ok()?;
    let psk_stem = psk_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("ut_ps2");
    let ps2_mesh = crate::assets::psk::read_psk(psk_stem, &psk_bytes).ok()?;
    let mut ref_char = IrCharacter::new(psk_stem);
    ref_char.skeleton = ps2_mesh.skeleton.clone();
    ref_char.mesh = ps2_mesh;
    ref_char.sync_mesh_skeleton();

    let mut opts = VertexToSkeletalOptions::for_preset(SkeletalBakePreset::HighFidelity);
    opts.reference_rig = Some(ref_char);
    let (mut baked, report) = bake_character_with_reference_rig(character, &opts).ok()?;
    if baked.animations.is_empty() || baked.mesh.vertices.is_empty() {
        return None;
    }
    // `All` is UE1's whole-timeline sequence: every frame again.
    baked
        .animations
        .retain(|a| !a.name.eq_ignore_ascii_case("All"));
    baked.mesh.morph_targets.clear();
    baked.mesh.morph_sequences.clear();
    baked.mesh.ensure_smooth_normals();
    let n_seq = baked.animations.len();
    *character = baked;
    Some(format!(
        "rigged with Epic's PS2 skeleton and weights from `{psk_stem}` ({} bones, {} helper), \
         {n_seq} PC sequences solved from the vertex animation: mean {:.2} UU, max {:.2} UU off the original",
        report.bone_count, report.aux_bone_count, report.mean_error_uu, report.max_error_uu
    ))
}

/// Locate a matching PS2 UT99 skeletal reference pair `(psk, psa)` for a PC UT99
/// vertex mesh (explicitly passed via `--anim-pkg` or auto-discovered from the
/// local PS2 UT99 skeletal asset folder).
fn find_ps2_reference_pair(
    char_name: &str,
    source_path: &Path,
    extra_paths: &[PathBuf],
) -> Option<(PathBuf, PathBuf)> {
    // 1. Explicit `.psk` + `.psa` passed via `--anim-pkg` / `--skins`.
    let explicit_psk = extra_paths
        .iter()
        .find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("psk")) && p.is_file())
        .cloned();
    let explicit_psa = extra_paths
        .iter()
        .find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("psa")) && p.is_file())
        .cloned();
    if let (Some(psk), Some(psa)) = (explicit_psk, explicit_psa) {
        return Some((psk, psa));
    }

    // 2. Match known UT99 humanoid archetypes (`BotPack.u` models) to Epic's
    //    PS2 UT99 skeletal reference meshes. (Non-BotPack UE1 meshes like
    //    `UPak.u :: marine` stay on the standalone UT2004 Biped fitter.)
    let low = char_name.to_ascii_lowercase();
    let (psk_name, psa_name): (&str, &str) = if low == "fcommando" {
        ("ut_ps2_fem_commando.psk", "ut_ps2_fem.psa")
    } else if low == "commando" {
        ("ut_ps2_male_commando.psk", "ut_ps2_male.psa")
    } else if low == "sgirl" {
        ("ut_ps2_fem_soldier.psk", "ut_ps2_fem.psa")
    } else if low == "soldier" || low == "boss" || low == "xan" {
        ("ut_ps2_male.psk", "ut_ps2_male.psa")
    } else if low == "tskm" || low.contains("skaarj") {
        ("ut_ps2_male_skaarj.psk", "ut_ps2_skaarj.psa")
    } else {
        return None;
    };

    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(env_dir) = std::env::var("UNREALIZER_UT99_PS2_DIR") {
        dirs.push(PathBuf::from(env_dir));
    }
    if let Some(parent) = std::path::absolute(source_path).ok()?.parent() {
        dirs.push(parent.to_path_buf());
        if let Some(grand) = parent.parent() {
            dirs.push(grand.join("ps2_skeletal"));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(
            PathBuf::from(home)
                .join("Projects/UT99 Characters for UT2004/work/01_extract/ps2_skeletal/src"),
        );
    }

    let find_ci = |dir: &Path, target: &str| -> Option<PathBuf> {
        std::fs::read_dir(dir).ok()?.flatten().find_map(|ent| {
            let p = ent.path();
            (p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(target)))
            .then_some(p)
        })
    };

    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        if let (Some(psk), Some(psa)) = (find_ci(&dir, psk_name), find_ci(&dir, psa_name)) {
            return Some((psk, psa));
        }
    }
    None
}

fn quat_to_mat3(q: Q) -> [[f32; 3]; 3] {
    let [x, y, z, w] = qnorm(q);
    [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - z * w),
            2.0 * (x * z + y * w),
        ],
        [
            2.0 * (x * y + z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - x * w),
        ],
        [
            2.0 * (x * z - y * w),
            2.0 * (y * z + x * w),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ]
}

fn mat3_mul_v3(m: &[[f32; 3]; 3], v: V3) -> V3 {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

/// Closest point to 2D point `p` on 2D triangle `(a, b, c)`: returns
/// `(barycentric [w0, w1, w2], squared_2d_distance)`.
fn closest_pt_uv_tri(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> ([f32; 3], f32) {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let ac = [c[0] - a[0], c[1] - a[1]];
    let ap = [p[0] - a[0], p[1] - a[1]];
    let d1 = ab[0] * ap[0] + ab[1] * ap[1];
    let d2 = ac[0] * ap[0] + ac[1] * ap[1];
    let eval = |w: [f32; 3]| -> ([f32; 3], f32) {
        let qx = w[0] * a[0] + w[1] * b[0] + w[2] * c[0];
        let qy = w[0] * a[1] + w[1] * b[1] + w[2] * c[1];
        (w, (p[0] - qx).powi(2) + (p[1] - qy).powi(2))
    };
    if d1 <= 0.0 && d2 <= 0.0 {
        return eval([1.0, 0.0, 0.0]);
    }
    let bp = [p[0] - b[0], p[1] - b[1]];
    let d3 = ab[0] * bp[0] + ab[1] * bp[1];
    let d4 = ac[0] * bp[0] + ac[1] * bp[1];
    if d3 >= 0.0 && d4 <= d3 {
        return eval([0.0, 1.0, 0.0]);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3).max(1e-12);
        return eval([1.0 - v, v, 0.0]);
    }
    let cp = [p[0] - c[0], p[1] - c[1]];
    let d5 = ab[0] * cp[0] + ab[1] * cp[1];
    let d6 = ac[0] * cp[0] + ac[1] * cp[1];
    if d6 >= 0.0 && d5 <= d6 {
        return eval([0.0, 0.0, 1.0]);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6).max(1e-12);
        return eval([1.0 - w, 0.0, w]);
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6)).max(1e-12);
        return eval([0.0, 1.0 - w, w]);
    }
    let denom = va + vb + vc;
    if !denom.is_finite() || denom <= 1e-12 {
        // Degenerate zero-area UV triangle: return closest vertex with valid barycentrics.
        let da = (p[0] - a[0]).powi(2) + (p[1] - a[1]).powi(2);
        let db = (p[0] - b[0]).powi(2) + (p[1] - b[1]).powi(2);
        let dc = (p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2);
        return if da <= db && da <= dc {
            ([1.0, 0.0, 0.0], da)
        } else if db <= dc {
            ([0.0, 1.0, 0.0], db)
        } else {
            ([0.0, 0.0, 1.0], dc)
        };
    }
    let v = (vb / denom).clamp(0.0, 1.0);
    let w = (vc / denom).clamp(0.0, 1.0 - v);
    eval([1.0 - v - w, v, w])
}

/// Solve exact 3D rigid alignment `(R, t)` with `det(R) = +1` minimizing
/// `sum_i w_i * || (R * p_i + t) - q_i ||^2` via Horn's unit-quaternion method
/// (4x4 symmetric Jacobi eigensolver — branch-free, never reflects, never blows up).
fn fit_rigid_horn(pairs: &[(V3, V3, f32)]) -> Option<([[f32; 3]; 3], V3)> {
    let mut wsum = 0.0f32;
    let mut valid_count = 0usize;
    let mut pbar = [0.0f32; 3];
    let mut qbar = [0.0f32; 3];
    for &(p, q, w) in pairs {
        if !w.is_finite()
            || w <= 0.0
            || !p.iter().all(|x| x.is_finite())
            || !q.iter().all(|x| x.is_finite())
        {
            continue;
        }
        wsum += w;
        valid_count += 1;
        for k in 0..3 {
            pbar[k] += w * p[k];
            qbar[k] += w * q[k];
        }
    }
    if !wsum.is_finite() || wsum < 1e-4 || valid_count < 3 {
        return None;
    }
    for k in 0..3 {
        pbar[k] /= wsum;
        qbar[k] /= wsum;
    }
    // Cross-covariance S = sum_i w_i * (p_i - pbar) * (q_i - qbar)^T
    let mut s = [[0.0f64; 3]; 3];
    let mut spread = 0.0f64;
    for &(p, q, w) in pairs {
        if !w.is_finite()
            || w <= 0.0
            || !p.iter().all(|x| x.is_finite())
            || !q.iter().all(|x| x.is_finite())
        {
            continue;
        }
        let wf = w as f64;
        let dp = [
            (p[0] - pbar[0]) as f64,
            (p[1] - pbar[1]) as f64,
            (p[2] - pbar[2]) as f64,
        ];
        let dq = [
            (q[0] - qbar[0]) as f64,
            (q[1] - qbar[1]) as f64,
            (q[2] - qbar[2]) as f64,
        ];
        spread += wf * (dp[0] * dp[0] + dp[1] * dp[1] + dp[2] * dp[2]);
        for r in 0..3 {
            for c in 0..3 {
                s[r][c] += wf * dp[r] * dq[c];
            }
        }
    }
    if !spread.is_finite() || spread < 1e-3 {
        return None;
    }
    let (sxx, sxy, sxz) = (s[0][0], s[0][1], s[0][2]);
    let (syx, syy, syz) = (s[1][0], s[1][1], s[1][2]);
    let (szx, szy, szz) = (s[2][0], s[2][1], s[2][2]);

    // Horn's 4x4 symmetric matrix N (quaternion ordering [w, x, y, z]).
    let mut a = [
        [sxx + syy + szz, syz - szy, szx - sxz, sxy - syx],
        [syz - szy, sxx - syy - szz, sxy + syx, szx + sxz],
        [szx - sxz, sxy + syx, -sxx + syy - szz, syz + szy],
        [sxy - syx, szx + sxz, syz + szy, -sxx - syy + szz],
    ];
    let mut v = [
        [1.0f64, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    // 20 Jacobi sweeps -> machine precision for 4x4 symmetric matrix.
    for _ in 0..20 {
        for p in 0..4 {
            for q in (p + 1)..4 {
                let apq = a[p][q];
                if apq.abs() < 1e-12 {
                    continue;
                }
                let tau = (a[q][q] - a[p][p]) / (2.0 * apq);
                let t = if tau >= 0.0 {
                    1.0 / (tau + (1.0 + tau * tau).sqrt())
                } else {
                    -1.0 / (-tau + (1.0 + tau * tau).sqrt())
                };
                let c = 1.0 / (1.0 + t * t).sqrt();
                let sn = t * c;
                let app = a[p][p] - t * apq;
                let aqq = a[q][q] + t * apq;
                a[p][p] = app;
                a[q][q] = aqq;
                a[p][q] = 0.0;
                a[q][p] = 0.0;
                #[allow(clippy::needless_range_loop)]
                for r in 0..4 {
                    if r != p && r != q {
                        let arp = a[r][p];
                        let arq = a[r][q];
                        a[r][p] = c * arp - sn * arq;
                        a[p][r] = a[r][p];
                        a[r][q] = sn * arp + c * arq;
                        a[q][r] = a[r][q];
                    }
                }
                for vr in &mut v {
                    let vrp = vr[p];
                    let vrq = vr[q];
                    vr[p] = c * vrp - sn * vrq;
                    vr[q] = sn * vrp + c * vrq;
                }
            }
        }
    }
    let mut best_col = 0usize;
    let mut best_ev = a[0][0];
    for (c, row) in a.iter().enumerate().skip(1) {
        if row[c] > best_ev {
            best_ev = row[c];
            best_col = c;
        }
    }
    // Convert [w, x, y, z] eigenvector to our Q = [x, y, z, w].
    let q_horn: Q = qnorm([
        v[1][best_col] as f32,
        v[2][best_col] as f32,
        v[3][best_col] as f32,
        v[0][best_col] as f32,
    ]);
    let r = quat_to_mat3(q_horn);
    let t = sub(qbar, mat3_mul_v3(&r, pbar));
    if !t.iter().all(|x| x.is_finite()) || !r.iter().flatten().all(|x| x.is_finite()) {
        return None;
    }
    Some((r, t))
}

/// Pose Epic's matching PS2 UT99 skeletal mesh into the exact same UT99
/// animation frame as the PC vertex mesh, transfer Epic's artist-authored PS2
/// skin weights via slot + UV + posed-3D matching, inverse-skin (`LBS^-1`)
/// every PC vertex back into PS2's clean A-pose bind pose, and attach the full
/// PS2 UT99 skeleton + animations directly onto the PC mesh.
fn transfer_ps2_rig_to_pc_ut99(
    character: &mut IrCharacter,
    psk_path: &Path,
    psa_path: &Path,
) -> Option<String> {
    let psk_bytes = std::fs::read(psk_path).ok()?;
    let psa_bytes = std::fs::read(psa_path).ok()?;
    let psk_stem = psk_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("ut_ps2");
    let ps2_mesh = crate::assets::psk::read_psk(psk_stem, &psk_bytes).ok()?;
    let (_, ps2_anims) = crate::assets::psk::read_psa(&psa_bytes, Some(&ps2_mesh.skeleton)).ok()?;
    if ps2_mesh.vertices.is_empty()
        || ps2_mesh.skeleton.bones.is_empty()
        || ps2_anims.iter().all(|seq| seq.tracks.is_empty())
        || character.mesh.vertices.is_empty()
    {
        return None;
    }

    // For PC `Boss` / `Xan`, prefer the manually rigged UT3 XanMk1 reference
    // (`SK_CH_XanMk1_MasterMesh.psk`) mapped 1-to-1 onto Epic's PS2 `ut_ps2_male`
    // skeleton & animations when present!
    let mesh_lower_is_boss = matches!(
        character.name.to_ascii_lowercase().as_str(),
        "boss" | "xan" | "tboss"
    );

    // 1. Collect shared UT99 sequences present in BOTH the PC vertex mesh and
    //    the PS2 `.psa`. For shared-UV-atlas models (`Soldier`/`SGirl`/
    //    `Commando`/`FCommando`), `StillSmFr` is ideal; for single-atlas 3D
    //    matching (`Boss`), put upright open-arm `Taunt1` / `WalkLg` FIRST so
    //    upper arms & forearms hang cleanly separated at the sides!
    const SHARED_SEQS_UV: &[(&str, &str)] = &[
        ("StillSmFr", "StillSmFr"),
        ("StillLgFr", "StillLgFr"),
        ("StillFrRp", "StillFrRp"),
        ("Breath1", "Breath1L"),
        ("Breath2", "Breath2L"),
        ("WalkLg", "WalkLg"),
        ("WalkSm", "WalkSm"),
        ("RunLg", "RunLg"),
        ("RunSm", "RunSm"),
        ("DuckWlkL", "DuckWlkL"),
        ("Taunt1", "Taunt1"),
        ("Victory1", "Victory1"),
        ("Flip", "Flip"),
    ];
    const SHARED_SEQS_3D: &[(&str, &str)] = &[
        ("Taunt1", "Taunt1"),
        ("WalkLg", "WalkLg"),
        ("WalkSm", "WalkSm"),
        ("StillLgFr", "StillLgFr"),
        ("StillSmFr", "StillSmFr"),
        ("RunLg", "RunLg"),
        ("RunSm", "RunSm"),
        ("Breath1", "Breath1L"),
        ("Victory1", "Victory1"),
    ];
    let seq_table = if mesh_lower_is_boss {
        SHARED_SEQS_3D
    } else {
        SHARED_SEQS_UV
    };
    let mut matched_pairs: Vec<(usize, usize, String)> = Vec::new();
    for &(pc_n, psa_n) in seq_table {
        if let (Some(pi), Some(si)) = (
            character
                .mesh
                .morph_sequences
                .iter()
                .position(|s| s.name.eq_ignore_ascii_case(pc_n)),
            ps2_anims
                .iter()
                .position(|a| a.name.eq_ignore_ascii_case(psa_n)),
        ) {
            matched_pairs.push((pi, si, format!("{pc_n}/{psa_n}")));
            if matched_pairs.len() >= 6 {
                break;
            }
        }
    }
    if matched_pairs.is_empty() {
        return None;
    }

    let n_pc = character.mesh.vertices.len();
    let n_ps2 = ps2_mesh.vertices.len();
    let n_bones = ps2_mesh.skeleton.bones.len();
    let ps2_rig = Rig::new(&ps2_mesh);
    let g_bind = ps2_rig.globals_at(None, 0.0);

    let sample_pc_frame = |pc_seq_idx: usize, frac: f32| -> Vec<V3> {
        let seq = &character.mesh.morph_sequences[pc_seq_idx];
        let nf = seq.num_frames.max(1) as usize;
        let off = ((frac * (nf.saturating_sub(1)) as f32).round() as usize).min(nf - 1);
        let frame_idx = seq.start_frame as usize + off;
        let mut pts: Vec<V3> = character.mesh.vertices.iter().map(|v| v.position).collect();
        if frame_idx > 0 {
            if let Some(mt) = character.mesh.morph_targets.get(frame_idx - 1) {
                if mt.position_deltas.len() == n_pc {
                    for (p, d) in pts.iter_mut().zip(mt.position_deltas.iter()) {
                        p[0] += d[0];
                        p[1] += d[1];
                        p[2] += d[2];
                    }
                }
            }
        }
        pts
    };

    type Affine3 = ([[f32; 3]; 3], V3);
    let pose_ps2_frame = |psa_seq_idx: usize, frac: f32| -> (Vec<V3>, Vec<Affine3>) {
        let seq = &ps2_anims[psa_seq_idx];
        // `Rig::globals_at` takes a frame number, not seconds.
        let frame = frac * seq.num_frames.saturating_sub(1) as f32;
        let g_pose = ps2_rig.globals_at(Some(seq), frame);
        let mut bm = Vec::with_capacity(n_bones);
        for b in 0..n_bones {
            let qd = qnorm(qmul(g_pose[b].q, qconj(g_bind[b].q)));
            let r = quat_to_mat3(qd);
            let t = sub(g_pose[b].t, mat3_mul_v3(&r, g_bind[b].t));
            bm.push((r, t));
        }
        let mut posed = Vec::with_capacity(n_ps2);
        for v in &ps2_mesh.vertices {
            if v.influences.is_empty() {
                posed.push(v.position);
                continue;
            }
            let mut acc = [0.0f32; 3];
            let mut wsum = 0.0f32;
            for inf in &v.influences {
                let bi = inf.bone as usize;
                if bi < n_bones && inf.weight > 0.0 {
                    let (r, t) = &bm[bi];
                    let tp = add(mat3_mul_v3(r, v.position), *t);
                    acc = add(acc, scale(tp, inf.weight));
                    wsum += inf.weight;
                }
            }
            posed.push(if wsum > 1e-5 {
                scale(acc, 1.0 / wsum)
            } else {
                v.position
            });
        }
        (posed, bm)
    };

    // 2. Sample primary shared pose (`StillSmFr[0]`) and find exact facing yaw
    //    using UV + 3D cost so front/back symmetry NEVER flips 180 degrees!
    let (pc0_seq, ps0_seq, ref matched_label) = matched_pairs[0];
    let pc_posed0 = sample_pc_frame(pc0_seq, 0.0);
    let (ps2_posed0, _bone_mats0) = pose_ps2_frame(ps0_seq, 0.0);

    let (pc_min0, pc_max0) = bounds(&pc_posed0);
    let (ps_min0, ps_max0) = bounds(&ps2_posed0);
    let pc_h0 = (pc_max0[2] - pc_min0[2]).max(1e-3);
    let ps_h = (ps_max0[2] - ps_min0[2]).max(1e-3);
    let scl = ps_h / pc_h0;

    let align_frame = |pc_f: &[V3], ps_f: &[V3], yaw_deg: f32| -> Vec<V3> {
        let (pmn, _) = bounds(pc_f);
        let (smn, _) = bounds(ps_f);
        let mut pcx = 0.0f32;
        let mut pcy = 0.0f32;
        for p in pc_f {
            pcx += p[0];
            pcy += p[1];
        }
        pcx /= pc_f.len() as f32;
        pcy /= pc_f.len() as f32;
        let mut scx = 0.0f32;
        let mut scy = 0.0f32;
        for p in ps_f {
            scx += p[0];
            scy += p[1];
        }
        scx /= ps_f.len() as f32;
        scy /= ps_f.len() as f32;
        let (s, c) = yaw_deg.to_radians().sin_cos();
        pc_f.iter()
            .map(|p| {
                let dx = (p[0] - pcx) * scl;
                let dy = (p[1] - pcy) * scl;
                let dz = (p[2] - pmn[2]) * scl;
                [dx * c - dy * s + scx, dx * s + dy * c + scy, dz + smn[2]]
            })
            .collect()
    };

    let pc_slot = vertex_slots(&character.mesh);
    let ps2_slot = vertex_slots(&ps2_mesh);
    let mut ps2_by_slot: BTreeMap<i32, Vec<usize>> = BTreeMap::new();
    for (qi, &sl) in ps2_slot.iter().enumerate() {
        ps2_by_slot.entry(sl).or_default().push(qi);
    }
    let shared_uv_atlas = ps2_by_slot.len() >= 3 && !mesh_lower_is_boss;

    // For single-atlas PS2 models like `ut_ps2_male_xan.PSK` whose UV atlas
    // does NOT match PC `BossSkins.utx`, score yaw purely on 3D geometry across
    // `StillSmFr` + a locomotion pose (so front/back never flips 180 deg!).
    let extra_yaw_pair: Option<(Vec<V3>, Vec<V3>)> = if !shared_uv_atlas && matched_pairs.len() >= 2
    {
        let (pci1, psi1, _) = matched_pairs
            .iter()
            .find(|(_, _, lbl)| {
                lbl.to_ascii_lowercase().contains("run")
                    || lbl.to_ascii_lowercase().contains("walk")
            })
            .unwrap_or(&matched_pairs[1]);
        Some((sample_pc_frame(*pci1, 0.25), pose_ps2_frame(*psi1, 0.25).0))
    } else {
        None
    };

    let yaw_uv_score = |yaw_deg: f32| -> f32 {
        let pts = align_frame(&pc_posed0, &ps2_posed0, yaw_deg);
        let mut ds: Vec<f32> = pts
            .iter()
            .enumerate()
            .map(|(vi, &p)| {
                let uv = character.mesh.vertices[vi].uv;
                ps2_posed0
                    .iter()
                    .enumerate()
                    .map(|(qi, &q)| {
                        let d3 = len(sub(p, q)) / ps_h;
                        if shared_uv_atlas {
                            let quv = ps2_mesh.vertices[qi].uv;
                            let duv = (uv[0] - quv[0]).hypot(uv[1] - quv[1]);
                            d3 + 0.50 * duv
                        } else {
                            d3
                        }
                    })
                    .fold(f32::INFINITY, f32::min)
            })
            .collect();
        ds.sort_by(|a, b| a.total_cmp(b));
        let mut score = ds[ds.len() / 2];
        if let Some((ref pc1, ref ps1)) = extra_yaw_pair {
            let pts1 = align_frame(pc1, ps1, yaw_deg);
            let mut ds1: Vec<f32> = pts1
                .iter()
                .map(|&p| {
                    ps1.iter()
                        .map(|&q| len(sub(p, q)) / ps_h)
                        .fold(f32::INFINITY, f32::min)
                })
                .collect();
            ds1.sort_by(|a, b| a.total_cmp(b));
            score += ds1[ds1.len() / 2];
        }
        score
    };

    let mut best_yaw = 0.0f32;
    let mut best_score = f32::INFINITY;
    for step in 0..24 {
        let yaw = step as f32 * 15.0;
        let sc = yaw_uv_score(yaw);
        if sc < best_score {
            best_score = sc;
            best_yaw = yaw;
        }
    }
    let coarse = best_yaw;
    for delta in -15..=15 {
        if delta == 0 {
            continue;
        }
        let yaw = coarse + delta as f32;
        let sc = yaw_uv_score(yaw);
        if sc < best_score {
            best_score = sc;
            best_yaw = yaw;
        }
    }

    // 3. Build multi-frame aligned trajectories ONLY across shared frames whose
    //    posed 3D shape genuinely matches PS2, and gate the primary pose so a
    //    wildly mismatched custom mesh cleanly falls back to standalone Biped!
    let mut pc_frames: Vec<Vec<V3>> = Vec::new();
    let mut ps2_frames: Vec<Vec<V3>> = Vec::new();
    let frame_median_dist = |pca: &[V3], psf: &[V3]| -> f32 {
        let mut ds: Vec<f32> = pca
            .iter()
            .map(|&p| {
                psf.iter()
                    .map(|&q| len(sub(p, q)))
                    .fold(f32::INFINITY, f32::min)
            })
            .collect();
        ds.sort_by(|a, b| a.total_cmp(b));
        ds[ds.len() / 2]
    };
    let pc_aligned0 = align_frame(&pc_posed0, &ps2_posed0, best_yaw);
    let best_med = frame_median_dist(&pc_aligned0, &ps2_posed0);
    if !best_med.is_finite() || best_med > 0.14 * ps_h {
        return None;
    }
    pc_frames.push(pc_aligned0);
    ps2_frames.push(ps2_posed0.clone());

    let frame_thresh = if shared_uv_atlas {
        0.055 * ps_h
    } else {
        0.085 * ps_h
    };
    for &(pci, psi, _) in matched_pairs.iter().skip(1) {
        for &ph in &[0.0f32, 0.5] {
            let pcf = sample_pc_frame(pci, ph);
            let (psf, _) = pose_ps2_frame(psi, ph);
            let pca = align_frame(&pcf, &psf, best_yaw);
            if frame_median_dist(&pca, &psf) <= frame_thresh {
                pc_frames.push(pca);
                ps2_frames.push(psf);
            }
        }
    }
    let pc_aligned = &pc_frames[0];

    // Collapse PS2 leaf/prop bones for ultra-low-poly PC vertex meshes:
    //   - `Finger*` / `Nub` / `Hand` -> `Forearm` (PC mitten hands have 3 tris)
    //   - `Toe*` -> `Foot` (PC boots are rigid 3-tri blocks; bent toes create
    //     a trailing "shark fin" behind the hip in `RunF`!)
    //   - `Bone_L_shoulder` / `Bone_R_shoulder` -> `Bip01 L/R UpperArm` (PS2
    //     pauldron prop bones are siblings of `UpperArm` under `Clavicle`, so
    //     IK moving `UpperArm` tears the shoulder pad away from the bicep!)
    // The full PS2 skeleton still retains every bone for UT2004 sockets.
    let find_bone_ci = |needle: &str| -> Option<u32> {
        let nl = needle.to_ascii_lowercase();
        ps2_mesh
            .skeleton
            .bones
            .iter()
            .position(|b| b.name.to_ascii_lowercase() == nl)
            .map(|i| i as u32)
    };
    let l_upper_idx = find_bone_ci("bip01 l upperarm");
    let r_upper_idx = find_bone_ci("bip01 r upperarm");
    let mut bone_collapse: Vec<u32> = (0..n_bones as u32).collect();
    for (b, slot) in bone_collapse.iter_mut().enumerate() {
        let nl = ps2_mesh.skeleton.bones[b].name.to_ascii_lowercase();
        if nl.contains("l_shoulder") || nl.contains("l shoulder") {
            if let Some(lu) = l_upper_idx {
                *slot = lu;
            }
        } else if nl.contains("r_shoulder") || nl.contains("r shoulder") {
            if let Some(ru) = r_upper_idx {
                *slot = ru;
            }
        } else if nl.contains("toe") {
            let mut cur = b;
            while ps2_mesh.skeleton.bones[cur].parent >= 0 {
                let p = ps2_mesh.skeleton.bones[cur].parent as usize;
                if p == cur || p >= n_bones {
                    break;
                }
                cur = p;
                let pl = ps2_mesh.skeleton.bones[cur].name.to_ascii_lowercase();
                if pl.contains("foot") || !pl.contains("toe") {
                    *slot = cur as u32;
                    break;
                }
            }
        } else if nl.contains("finger") || nl.contains("nub") || nl.contains("hand") {
            let mut cur = b;
            while ps2_mesh.skeleton.bones[cur].parent >= 0 {
                let p = ps2_mesh.skeleton.bones[cur].parent as usize;
                if p == cur || p >= n_bones {
                    break;
                }
                cur = p;
                let pl = ps2_mesh.skeleton.bones[cur].name.to_ascii_lowercase();
                if pl.contains("forearm")
                    || (!pl.contains("finger") && !pl.contains("nub") && !pl.contains("hand"))
                {
                    *slot = cur as u32;
                    break;
                }
            }
        }
    }

    // 4. Weld coincident PC seam vertices (within 0.05 UU in frame 0) so
    //    split-UV vertices at the exact same 3D corner ALWAYS share identical
    //    weights & bind positions (zero seam tearing!).
    let mut weld_of = vec![0usize; n_pc];
    let mut weld_members: Vec<Vec<usize>> = Vec::new();
    let mut weld_pos0: Vec<V3> = Vec::new();
    for (vi, &p) in pc_aligned.iter().enumerate() {
        if let Some((wi, _)) = weld_pos0
            .iter()
            .enumerate()
            .find(|(_, &q)| len(sub(p, q)) < 0.05)
        {
            weld_of[vi] = wi;
            weld_members[wi].push(vi);
        } else {
            let wi = weld_pos0.len();
            weld_of[vi] = wi;
            weld_pos0.push(p);
            weld_members.push(vec![vi]);
        }
    }

    // 5. Auto-map each PC material slot to its matching PS2 slot via posed 3D + UV cost.
    let mut pc_to_ps2_slot: HashMap<i32, i32> = HashMap::new();
    let mut unique_pc_slots: Vec<i32> = pc_slot.clone();
    unique_pc_slots.sort_unstable();
    unique_pc_slots.dedup();
    for &sl_pc in &unique_pc_slots {
        let pc_idxs: Vec<usize> = pc_slot
            .iter()
            .enumerate()
            .filter_map(|(i, &s)| (s == sl_pc).then_some(i))
            .collect();
        if pc_idxs.is_empty() {
            continue;
        }
        let mut best_sl = sl_pc;
        let mut best_s = f32::INFINITY;
        for (&sl_ps2, q_idxs) in &ps2_by_slot {
            if q_idxs.is_empty() {
                continue;
            }
            let mut costs: Vec<f32> = pc_idxs
                .iter()
                .map(|&vi| {
                    let p = pc_aligned[vi];
                    let uv = character.mesh.vertices[vi].uv;
                    q_idxs
                        .iter()
                        .map(|&qi| {
                            let d3 = len(sub(p, ps2_posed0[qi])) / ps_h;
                            let quv = ps2_mesh.vertices[qi].uv;
                            let duv = (uv[0] - quv[0]).hypot(uv[1] - quv[1]);
                            d3 + 0.35 * duv
                        })
                        .fold(f32::INFINITY, f32::min)
                })
                .collect();
            costs.sort_by(|a, b| a.total_cmp(b));
            let med = costs[costs.len() / 2];
            if med < best_s {
                best_s = med;
                best_sl = sl_ps2;
            }
        }
        pc_to_ps2_slot.insert(sl_pc, best_sl);
    }

    // 6. Transfer Epic's artist-authored PS2 skin weights AND PS2 bind-pose
    //    surface points per WELDED 3D vertex!
    //    - When PC & PS2 share the exact 4-slot UV atlas (`ps2_by_slot.len() >= 3`:
    //      Soldier, SGirl, Commando, FCommando), perform exact **2D UV-triangle
    //      barycentric correspondence** (with 3D multi-frame + Left/Right
    //      hemisphere tie-breaker for mirrored arm/leg UVs). Every matched PC
    //      body vertex lands at its exact barycentric position on PS2's upright
    //      bind surface (0 deg elbow lift, 0 deg hunch, 0 deg arm droop!), while
    //      PC-only geometry (`duv >= 0.03`, e.g. Commando antenna / SGirl ponytail)
    //      rides rigidly via per-bone Horn Procrustes!
    //    - When PS2 has a single repacked atlas (`ut_ps2_male_xan` for Boss),
    //      match via multi-frame 3D trajectory + L/R hemisphere guard + per-bone
    //      Horn Procrustes (with 1-ring joint anchoring so limb cylinders never drift).
    let bone_side: Vec<i8> = ps2_mesh
        .skeleton
        .bones
        .iter()
        .map(|b| {
            let nl = b.name.to_ascii_lowercase();
            if nl.contains(" l ") || nl.contains("_l_") {
                -1
            } else if nl.contains(" r ") || nl.contains("_r_") {
                1
            } else {
                0
            }
        })
        .collect();
    // PS2 bind X sign for left vs right side (in PS2 space Left is +X, Right is -X).
    let ps2_mid_x = {
        let mut sx = 0.0f32;
        for v in &ps2_mesh.vertices {
            sx += v.position[0];
        }
        sx / n_ps2.max(1) as f32
    };
    let ps2_l_sign: f32 = {
        let mut s = 0.0f32;
        for (b, &sd) in bone_side.iter().enumerate() {
            if sd == -1 {
                s += g_bind[b].t[0] - ps2_mid_x;
            } else if sd == 1 {
                s -= g_bind[b].t[0] - ps2_mid_x;
            }
        }
        if s >= 0.0 {
            1.0
        } else {
            -1.0
        }
    };
    let ps2_vert_side: Vec<i8> = ps2_mesh
        .vertices
        .iter()
        .map(|v| {
            v.influences
                .iter()
                .max_by(|a, b| a.weight.total_cmp(&b.weight))
                .and_then(|i| bone_side.get(i.bone as usize).copied())
                .unwrap_or(0)
        })
        .collect();

    // Group PS2 triangles by material slot for exact barycentric UV lookup.
    let mut ps2_tris_by_slot: HashMap<i32, Vec<[usize; 3]>> = HashMap::new();
    for sec in &ps2_mesh.sections {
        let sl = sec.material_index;
        let start = sec.first_index as usize;
        let end = (start + sec.index_count as usize).min(ps2_mesh.indices.len());
        for tri in ps2_mesh.indices[start..end].as_chunks::<3>().0 {
            let q = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
            if q[0] < n_ps2 && q[1] < n_ps2 && q[2] < n_ps2 {
                ps2_tris_by_slot.entry(sl).or_default().push(q);
            }
        }
    }

    let all_ps2: Vec<usize> = (0..n_ps2).collect();
    let n_fr = pc_frames.len().max(1) as f32;
    let nw = weld_members.len();
    let mut weld_infs: Vec<Vec<IrInfluence>> = Vec::with_capacity(nw);
    let mut weld_target_bind: Vec<V3> = Vec::with_capacity(nw);
    let mut weld_target_bone: Vec<usize> = Vec::with_capacity(nw);
    let mut weld_target_raw_bone: Vec<usize> = Vec::with_capacity(nw);
    let mut weld_uv_dist: Vec<f32> = Vec::with_capacity(nw);
    let mut weld_match_err: Vec<f32> = Vec::with_capacity(nw);

    for members in &weld_members {
        let rep = members[0];
        // Average lateral coordinate across locomotion/neutral frames (skipping
        // `StillSmFr[0]` when other matched frames exist, since hands cross near
        // the centerline in `StillSmFr[0]`) -> rock-solid L/R side even for Boss!
        let side_frames = if pc_frames.len() > 1 {
            &pc_frames[1..]
        } else {
            &pc_frames[..]
        };
        let avg_x: f32 =
            side_frames.iter().map(|f| f[rep][0]).sum::<f32>() / side_frames.len().max(1) as f32;
        let lat = (avg_x - ps2_mid_x) * ps2_l_sign;
        let side_thresh = if shared_uv_atlas {
            0.04 * ps_h
        } else {
            0.015 * ps_h
        };
        let pc_side: i8 = if lat > side_thresh {
            -1 // Left
        } else if lat < -side_thresh {
            1 // Right
        } else {
            0
        };

        if shared_uv_atlas {
            // Exact 2D UV-triangle barycentric correspondence on mapped material slots!
            let mut best_cost = f32::INFINITY;
            let mut best_duv = f32::INFINITY;
            let mut best_tri = [0usize; 3];
            let mut best_bary = [1.0f32, 0.0, 0.0];

            for &vi in members {
                let uv = character.mesh.vertices[vi].uv;
                let mapped_sl = pc_to_ps2_slot.get(&pc_slot[vi]).copied().unwrap_or(0);
                let Some(tris) = ps2_tris_by_slot.get(&mapped_sl) else {
                    continue;
                };
                for &t in tris {
                    let (bary, duv2) = closest_pt_uv_tri(
                        uv,
                        ps2_mesh.vertices[t[0]].uv,
                        ps2_mesh.vertices[t[1]].uv,
                        ps2_mesh.vertices[t[2]].uv,
                    );
                    let duv = duv2.sqrt();
                    if duv > best_cost {
                        continue;
                    }
                    let mut d_sum = 0.0f32;
                    for k in 0..pc_frames.len() {
                        let q_pos = add(
                            add(
                                scale(ps2_frames[k][t[0]], bary[0]),
                                scale(ps2_frames[k][t[1]], bary[1]),
                            ),
                            scale(ps2_frames[k][t[2]], bary[2]),
                        );
                        d_sum += len(sub(pc_frames[k][rep], q_pos)) / ps_h;
                    }
                    let d_traj = d_sum / n_fr;
                    // Majority side of this PS2 triangle
                    let ts_sum = ps2_vert_side[t[0]] + ps2_vert_side[t[1]] + ps2_vert_side[t[2]];
                    let ts = ts_sum.signum();
                    let side_pen = if pc_side != 0 && ts != 0 && pc_side != ts {
                        0.35
                    } else {
                        0.0
                    };
                    let cost = duv + 0.55 * d_traj + side_pen;
                    if cost.is_finite() && cost < best_cost {
                        best_cost = cost;
                        best_duv = duv;
                        best_tri = t;
                        best_bary = bary;
                    }
                }
            }

            // If no mapped-slot triangle matched (e.g. empty slot), fall back
            // to nearest PS2 vertex in 3D instead of defaulting to vertex 0.
            if !best_cost.is_finite() {
                if let Some((qi, d3)) = all_ps2
                    .iter()
                    .map(|&qi| (qi, len(sub(pc_frames[0][rep], ps2_frames[0][qi])) / ps_h))
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                {
                    best_tri = [qi, qi, qi];
                    best_bary = [1.0, 0.0, 0.0];
                    best_duv = 1.0;
                    best_cost = d3;
                }
            }

            let tgt_bind = add(
                add(
                    scale(ps2_mesh.vertices[best_tri[0]].position, best_bary[0]),
                    scale(ps2_mesh.vertices[best_tri[1]].position, best_bary[1]),
                ),
                scale(ps2_mesh.vertices[best_tri[2]].position, best_bary[2]),
            );
            let mut bone_w: HashMap<u32, f32> = HashMap::new();
            let mut raw_bone_w: HashMap<u32, f32> = HashMap::new();
            for j in 0..3 {
                let bj = best_bary[j];
                if bj <= 1e-6 {
                    continue;
                }
                for inf in &ps2_mesh.vertices[best_tri[j]].influences {
                    if (inf.bone as usize) < n_bones && inf.weight > 0.0 {
                        *raw_bone_w.entry(inf.bone).or_insert(0.0) += bj * inf.weight;
                        let mapped_bone = bone_collapse[inf.bone as usize];
                        *bone_w.entry(mapped_bone).or_insert(0.0) += bj * inf.weight;
                    }
                }
            }
            let raw_dom_b = raw_bone_w
                .into_iter()
                .max_by(|a, b| a.1.total_cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                .map(|(b, _)| b as usize)
                .unwrap_or(0);
            let mut infs: Vec<IrInfluence> = bone_w
                .into_iter()
                .map(|(bone, weight)| IrInfluence { bone, weight })
                .collect();
            infs.sort_by(|a, b| {
                b.weight
                    .total_cmp(&a.weight)
                    .then_with(|| a.bone.cmp(&b.bone))
            });
            infs.truncate(4);
            let sum: f32 = infs.iter().map(|i| i.weight).sum();
            if sum > 1e-6 {
                for i in &mut infs {
                    i.weight /= sum;
                }
            } else {
                infs = vec![IrInfluence {
                    bone: 0,
                    weight: 1.0,
                }];
            }
            let dom_b = infs[0].bone as usize;
            weld_infs.push(infs);
            weld_target_bind.push(tgt_bind);
            weld_target_bone.push(dom_b);
            weld_target_raw_bone.push(raw_dom_b);
            weld_uv_dist.push(best_duv);
            weld_match_err.push(best_cost);
        } else {
            // Single-atlas PS2 model (e.g. Xan/Boss): multi-frame 3D trajectory
            // across StillSmFr + Walk/Run/Taunt naturally separates L vs R limbs
            // (never force bind-pose `pc_side`, which mislabels cross-chest hands!).
            let mut scored: Vec<(f32, usize)> = all_ps2
                .iter()
                .map(|&qi| {
                    let mut d_sum = 0.0f32;
                    for k in 0..pc_frames.len() {
                        d_sum += len(sub(pc_frames[k][rep], ps2_frames[k][qi])) / ps_h;
                    }
                    let d_traj = d_sum / n_fr;
                    (d_traj, qi)
                })
                .collect();
            scored.sort_by(|a, b| a.0.total_cmp(&b.0));

            let best_cost = scored.first().map(|x| x.0).unwrap_or(1.0);
            let raw_dom_b = scored
                .first()
                .and_then(|&(_, qi)| {
                    ps2_mesh.vertices[qi]
                        .influences
                        .iter()
                        .max_by(|a, b| a.weight.total_cmp(&b.weight))
                        .map(|i| i.bone as usize)
                })
                .unwrap_or(0);
            let mut bone_w: HashMap<u32, f32> = HashMap::new();
            let mut tgt_acc = [0.0f32; 3];
            let mut tgt_w = 0.0f32;
            let take_k = 3.min(scored.len());
            for &(c, qi) in scored.iter().take(take_k) {
                let kw = 1.0 / (c + 0.005).powi(2);
                tgt_acc = add(tgt_acc, scale(ps2_mesh.vertices[qi].position, kw));
                tgt_w += kw;
                for inf in &ps2_mesh.vertices[qi].influences {
                    if (inf.bone as usize) < n_bones && inf.weight > 0.0 {
                        let mapped_bone = bone_collapse[inf.bone as usize];
                        *bone_w.entry(mapped_bone).or_insert(0.0) += kw * inf.weight;
                    }
                }
            }
            let mut infs: Vec<IrInfluence> = bone_w
                .into_iter()
                .map(|(bone, weight)| IrInfluence { bone, weight })
                .collect();
            infs.sort_by(|a, b| {
                b.weight
                    .total_cmp(&a.weight)
                    .then_with(|| a.bone.cmp(&b.bone))
            });
            infs.truncate(4);
            let sum: f32 = infs.iter().map(|i| i.weight).sum();
            if sum > 1e-6 {
                for i in &mut infs {
                    i.weight /= sum;
                }
            } else {
                infs = vec![IrInfluence {
                    bone: 0,
                    weight: 1.0,
                }];
            }
            let tgt_bind = if tgt_w > 1e-6 {
                scale(tgt_acc, 1.0 / tgt_w)
            } else {
                ps2_mesh.vertices[0].position
            };
            let dom_b = infs[0].bone as usize;
            weld_infs.push(infs);
            weld_target_bind.push(tgt_bind);
            weld_target_bone.push(dom_b);
            weld_target_raw_bone.push(raw_dom_b);
            weld_uv_dist.push(1.0); // Force Procrustes for single-atlas Boss
            weld_match_err.push(best_cost);
        }
    }

    // 7. Skeleton-tree adjacency cleanup + Per-Bone Horn Rigid Procrustes!
    //    First clean any tiny cross-limb islands (`tree_dist >= 4` or L-vs-R),
    //    then fit an exact `SO(3)` rigid transform `(R_b, t_b)` for each bone
    //    mapping `weld_pos0[u] -> weld_target_bind[u]` directly into the
    //    upright PS2 bind pose — ZERO hunch, ZERO `LBS^-1` pose mismatch, and
    //    100% rigid preservation of original PC mesh geometry!
    let mut skel_adj: Vec<Vec<usize>> = vec![Vec::new(); n_bones];
    for (b, bone) in ps2_mesh.skeleton.bones.iter().enumerate() {
        if bone.parent >= 0 && (bone.parent as usize) < n_bones && bone.parent as usize != b {
            let p = bone.parent as usize;
            skel_adj[b].push(p);
            skel_adj[p].push(b);
        }
    }
    let mut bone_dist = vec![vec![99usize; n_bones]; n_bones];
    for (src, dist_row) in bone_dist.iter_mut().enumerate() {
        dist_row[src] = 0;
        let mut q = VecDeque::new();
        q.push_back(src);
        while let Some(u) = q.pop_front() {
            let nd = dist_row[u] + 1;
            for &nb in &skel_adj[u] {
                if nd < dist_row[nb] {
                    dist_row[nb] = nd;
                    q.push_back(nb);
                }
            }
        }
    }

    let mut w_adj: Vec<Vec<(usize, f32)>> = vec![Vec::new(); nw];
    for tri in character.mesh.indices.as_chunks::<3>().0 {
        let a = weld_of[tri[0] as usize];
        let b = weld_of[tri[1] as usize];
        let c = weld_of[tri[2] as usize];
        for (u, v) in [(a, b), (b, c), (c, a)] {
            if u != v && !w_adj[u].iter().any(|&(nb, _)| nb == v) {
                let d0 = len(sub(weld_pos0[u], weld_pos0[v]));
                w_adj[u].push((v, d0));
                w_adj[v].push((u, d0));
            }
        }
    }

    let is_incompat = |b1: usize, b2: usize| -> bool {
        let opp_side = bone_side[b1] != 0 && bone_side[b2] != 0 && bone_side[b1] != bone_side[b2];
        bone_dist[b1][b2] >= 4 || opp_side
    };

    // Pass A: Heal tiny incompatible bone-island clusters (<= 8 verts).
    for _ in 0..4 {
        let dom_bone: Vec<usize> = weld_infs
            .iter()
            .map(|infs| infs.first().map(|i| i.bone as usize).unwrap_or(0))
            .collect();
        let mut visited = vec![false; nw];
        let mut changed = false;
        for start in 0..nw {
            if visited[start] {
                continue;
            }
            let b0 = dom_bone[start];
            let mut comp = Vec::new();
            let mut q = VecDeque::new();
            visited[start] = true;
            q.push_back(start);
            while let Some(u) = q.pop_front() {
                comp.push(u);
                for &(nb, _) in &w_adj[u] {
                    if !visited[nb]
                        && !is_incompat(dom_bone[nb], b0)
                        && bone_dist[dom_bone[nb]][b0] <= 1
                    {
                        visited[nb] = true;
                        q.push_back(nb);
                    }
                }
            }
            if comp.len() > 8 {
                continue;
            }
            let comp_set: HashSet<usize> = comp.iter().copied().collect();
            let mut boundary_nbs: Vec<usize> = Vec::new();
            for &u in &comp {
                for &(nb, _) in &w_adj[u] {
                    if !comp_set.contains(&nb) {
                        boundary_nbs.push(nb);
                    }
                }
            }
            if boundary_nbs.is_empty()
                || !boundary_nbs.iter().any(|&nb| is_incompat(dom_bone[nb], b0))
            {
                continue;
            }
            // Pick majority boundary neighbor.
            if let Some(&nb_best) = boundary_nbs.iter().max_by_key(|&&nb| {
                let bn = dom_bone[nb];
                boundary_nbs.iter().filter(|&&m| dom_bone[m] == bn).count()
            }) {
                let new_infs = weld_infs[nb_best].clone();
                for &u in &comp {
                    weld_infs[u] = new_infs.clone();
                }
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Solve per-bone Horn rigid Procrustes `(R_b, t_b)`: `weld_pos0 -> weld_target_bind`!
    // Give 3x weight to vertices whose UN-COLLAPSED PS2 bone equals `b` while
    // retaining collapsed neighbors so thin cylinders (`FCommando` arms) never
    // become under-constrained!
    let mut bone_procrustes: Vec<Option<Affine3>> = vec![None; n_bones];
    for (b, slot) in bone_procrustes.iter_mut().enumerate() {
        let mut pairs: Vec<(V3, V3, f32)> = Vec::new();
        for u in 0..nw {
            if weld_target_bone[u] != b {
                continue;
            }
            if let Some(inf) = weld_infs[u].iter().find(|i| i.bone as usize == b) {
                if inf.weight >= 0.30 {
                    let conf = 1.0 / (weld_match_err[u] + 0.02).powi(2);
                    let raw_boost = if weld_target_raw_bone[u] == b {
                        3.0
                    } else {
                        1.0
                    };
                    pairs.push((
                        weld_pos0[u],
                        weld_target_bind[u],
                        inf.weight * conf * raw_boost,
                    ));
                }
            }
        }
        if pairs.len() >= 4 {
            *slot = fit_rigid_horn(&pairs);
        }
    }
    // Global fallback rigid transform (for any tiny bone whose whole ancestor chain had < 4 verts).
    let global_pairs: Vec<(V3, V3, f32)> = (0..nw)
        .map(|u| {
            let conf = 1.0 / (weld_match_err[u] + 0.02).powi(2);
            (weld_pos0[u], weld_target_bind[u], conf)
        })
        .collect();
    let fallback_rt: Affine3 = fit_rigid_horn(&global_pairs).unwrap_or((
        [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        [0.0, 0.0, 0.0],
    ));
    let mut bone_rt: Vec<Affine3> = Vec::with_capacity(n_bones);
    for b in 0..n_bones {
        if let Some(rt) = bone_procrustes[b] {
            bone_rt.push(rt);
        } else {
            let mut cur = b;
            let mut found = None;
            while ps2_mesh.skeleton.bones[cur].parent >= 0 {
                let p = ps2_mesh.skeleton.bones[cur].parent as usize;
                if p == cur || p >= n_bones {
                    break;
                }
                cur = p;
                if let Some(rt) = bone_procrustes[cur] {
                    found = Some(rt);
                    break;
                }
            }
            bone_rt.push(found.unwrap_or(fallback_rt));
        }
    }

    let apply_procrustes = |p0: V3, infs: &[IrInfluence]| -> V3 {
        let mut acc = [0.0f32; 3];
        for inf in infs {
            let (rb, tb) = &bone_rt[inf.bone as usize];
            let tp = add(mat3_mul_v3(rb, p0), *tb);
            acc = add(acc, scale(tp, inf.weight));
        }
        acc
    };

    let mut weld_bind: Vec<V3> = (0..nw)
        .map(|u| {
            let p_proc = apply_procrustes(weld_pos0[u], &weld_infs[u]);
            // On shared-UV-atlas characters (`Soldier`, `SGirl`, `Commando`,
            // `FCommando`), vertices with an exact UV-triangle match (`duv < 0.035`)
            // sit directly on PS2's upright barycentric bind surface (eliminating
            // ANY 1D cylinder drift on Male/Female UpperArm/Forearm!), while PC-only
            // extras (`duv >= 0.035`, e.g. Commando antenna / SGirl ponytail) ride
            // rigidly via Horn Procrustes!
            if shared_uv_atlas
                && weld_uv_dist[u] < 0.035
                && weld_target_bone[u] == weld_infs[u][0].bone as usize
            {
                let alpha = (1.0 - (weld_uv_dist[u] / 0.035)).clamp(0.0, 1.0);
                let alpha = alpha * alpha * (3.0 - 2.0 * alpha); // smoothstep
                add(
                    scale(weld_target_bind[u], alpha),
                    scale(p_proc, 1.0 - alpha),
                )
            } else {
                p_proc
            }
        })
        .collect();

    // Pass B: Per-vertex edge-stretch & skeleton-incompatibility cleanup
    //         using the exact Horn Procrustes bone transforms!
    for _ in 0..6 {
        let mut changed = false;
        for u in 0..nw {
            if w_adj[u].is_empty() {
                continue;
            }
            let b_u = weld_infs[u].first().map(|i| i.bone as usize).unwrap_or(0);
            let edge_err = |pos_u: V3, bone_u: usize| -> (f32, bool) {
                let mut sum_err = 0.0f32;
                let mut bad = false;
                for &(nb, d0) in &w_adj[u] {
                    let d1 = len(sub(pos_u, weld_bind[nb]));
                    let b_nb = weld_infs[nb].first().map(|i| i.bone as usize).unwrap_or(0);
                    let inc = is_incompat(bone_u, b_nb);
                    sum_err += (d1 - d0).abs()
                        + if inc {
                            15.0 * bone_dist[bone_u][b_nb].max(4) as f32
                        } else {
                            0.0
                        };
                    if d1 > (d0 * 1.50).max(d0 + 5.0) || inc {
                        bad = true;
                    }
                }
                (sum_err, bad)
            };
            let (cur_err, is_bad) = edge_err(weld_bind[u], b_u);
            if !is_bad {
                continue;
            }
            let mut best_err = cur_err;
            let mut best_cand: Option<(Vec<IrInfluence>, V3)> = None;
            for &(nb, _) in &w_adj[u] {
                let cand_infs = &weld_infs[nb];
                let b_c = cand_infs.first().map(|i| i.bone as usize).unwrap_or(0);
                let cand_pos = apply_procrustes(weld_pos0[u], cand_infs);
                let (e, _) = edge_err(cand_pos, b_c);
                if e + 0.5 < best_err {
                    best_err = e;
                    best_cand = Some((cand_infs.clone(), cand_pos));
                }
            }
            if let Some((ci, cp)) = best_cand {
                weld_infs[u] = ci;
                weld_bind[u] = cp;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    for (vi, &wi) in weld_of.iter().enumerate() {
        character.mesh.vertices[vi].position = weld_bind[wi];
        character.mesh.vertices[vi].influences = weld_infs[wi].clone();
    }

    character.mesh.morph_targets.clear();
    character.mesh.morph_sequences.clear();
    character.mesh.legacy_placement = None;
    character.skeleton = ps2_mesh.skeleton;
    character.sync_mesh_skeleton();
    let mut ps2_anims = ps2_anims;
    sanitize_ps2_anims(&mut ps2_anims, &character.skeleton);
    character.animations = ps2_anims;
    character.mesh.ensure_smooth_normals();

    Some(format!(
        "transferred PS2 UT99 skeleton & artist weights from `{psk_stem}` via {} shared poses (primary `{matched_label}`, yaw {best_yaw:.0} deg, median fit {:.1}% H, {} sequences)",
        pc_frames.len(),
        (best_med / ps_h) * 100.0,
        character.animations.len()
    ))
}

/// True for a wide horizontal quadruped barrel (e.g. UT99 `TCowMesh`) whose
/// chest & belly fill the lower central region (`0.24 H..0.52 H`) across both axes.
fn is_quadruped_barrel(wpos: &[V3], lo: V3, hi: V3, z0: f32, h: f32) -> bool {
    if !h.is_finite() || h <= 0.0 || wpos.is_empty() {
        return false;
    }
    let x_span = hi[0] - lo[0];
    let y_span = hi[1] - lo[1];
    if x_span.min(y_span) < 0.65 * h {
        return false;
    }
    let mut bx_lo = f32::INFINITY;
    let mut bx_hi = f32::NEG_INFINITY;
    let mut by_lo = f32::INFINITY;
    let mut by_hi = f32::NEG_INFINITY;
    let cx = 0.5 * (lo[0] + hi[0]);
    let cy = 0.5 * (lo[1] + hi[1]);
    let mut low_mid = 0usize;
    for p in wpos {
        if p[2] >= z0 + 0.24 * h && p[2] <= z0 + 0.52 * h {
            bx_lo = bx_lo.min(p[0]);
            bx_hi = bx_hi.max(p[0]);
            by_lo = by_lo.min(p[1]);
            by_hi = by_hi.max(p[1]);
            if p[2] <= z0 + 0.48 * h && (p[0] - cx).abs() < 0.22 * h && (p[1] - cy).abs() < 0.22 * h
            {
                low_mid += 1;
            }
        }
    }
    let band_min = (bx_hi - bx_lo).min(by_hi - by_lo);
    let band_max = (bx_hi - bx_lo).max(by_hi - by_lo);
    band_max >= 0.60 * h && band_min >= 0.35 * h && low_mid >= 12
}

/// Detect a second, lower arm pair in the lateral arm reach set. `points`
/// are `(z, lateral distance)`. Bins the set by height (0.04 H) and keeps the
/// widest lateral reach per bin; a bin whose reach is under 80% of the widest
/// bins both above and below it (each side holding at least 8 points) is a
/// neck between two arms. Returns the height to cut at (the top of that
/// bin), or `None` for an ordinary single arm.
fn lower_arm_pair_cut(points: &[(f32, f32)], h: f32) -> Option<f32> {
    if points.len() < 16 || h <= 0.0 {
        return None;
    }
    let bin_h = 0.04 * h;
    let z_min = points.iter().map(|p| p.0).fold(f32::INFINITY, f32::min);
    let nbins = points
        .iter()
        .map(|p| ((p.0 - z_min) / bin_h) as usize)
        .max()?
        + 1;
    let mut reach = vec![0.0f32; nbins];
    let mut count = vec![0usize; nbins];
    for &(z, lat) in points {
        let b = ((z - z_min) / bin_h) as usize;
        reach[b] = reach[b].max(lat);
        count[b] += 1;
    }
    // Walk from the top down so the highest neck wins.
    for i in (1..nbins.saturating_sub(1)).rev() {
        if count[i] == 0 {
            continue;
        }
        let above = reach[i + 1..].iter().copied().fold(0.0, f32::max);
        let below = reach[..i].iter().copied().fold(0.0, f32::max);
        let n_above: usize = count[i + 1..].iter().sum();
        let n_below: usize = count[..i].iter().sum();
        if n_above >= 8 && n_below >= 8 && reach[i] <= 0.8 * above.min(below) {
            return Some(z_min + (i + 1) as f32 * bin_h);
        }
    }
    None
}

/// Clean PS2 `.psa` tracks before they drive the PC mesh: the shipped
/// `ut_ps2_skaarj.PSA` holds NaN translations (`DodgeB`) and child-bone
/// translations that disagree with the `.psk` bind. Only the root and
/// pelvis keep animated translation (non-finite keys fall back to bind);
/// every other bone holds its bind translation. Degenerate rotation keys
/// fall back to the bind rotation.
fn sanitize_ps2_anims(anims: &mut [IrAnimSequence], skeleton: &IrSkeleton) {
    let finite = |v: &[f32]| v.iter().all(|c| c.is_finite());
    for seq in anims {
        for tr in &mut seq.tracks {
            let Some(bone) = skeleton.bones.get(tr.bone) else {
                continue;
            };
            let moves = tr.bone == 0 || bone.name.eq_ignore_ascii_case("bip01 pelvis");
            for t in &mut tr.translations {
                if !moves || !finite(t) {
                    *t = bone.bind_translation;
                }
            }
            let bind_q = qnorm(bone.bind_rotation);
            for q in &mut tr.rotations {
                let norm2: f32 = q.iter().map(|c| c * c).sum();
                if !finite(q) || norm2 < 1e-8 {
                    *q = bind_q;
                }
            }
        }
    }
}

fn vertex_slots(mesh: &crate::ir::IrSkeletalMesh) -> Vec<i32> {
    let mut slots = vec![0i32; mesh.vertices.len()];
    for sec in &mesh.sections {
        let start = sec.first_index as usize;
        let end = (start + sec.index_count as usize).min(mesh.indices.len());
        for &idx in &mesh.indices[start..end] {
            if let Some(s) = slots.get_mut(idx as usize) {
                *s = sec.material_index;
            }
        }
    }
    slots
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
    let mut psa_paths: Vec<PathBuf> = extra_paths
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("psa")))
        .cloned()
        .collect();
    let explicit = !psa_paths.is_empty();
    if !explicit {
        if let Some(parent) = std::path::absolute(source_path)?.parent() {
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
                        psa_paths.push(found.clone());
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
    let mut seen = HashSet::new();
    for pp in &psa_paths {
        let psa_bytes = std::fs::read(pp)?;
        let (_, mut seqs) = crate::assets::psk::read_psa(&psa_bytes, Some(&mesh.skeleton))?;
        if seqs.iter().all(|seq| seq.tracks.is_empty()) {
            let message = format!(
                "PSA `{}` has no animation tracks matching PSK `{}`",
                pp.display(),
                source_path.display()
            );
            if explicit {
                return Err(crate::error::ParseError::EmptyAsset(message));
            }
            notes.push(format!("ignored {message}"));
            continue;
        }
        if psa_paths.len() > 1 {
            seqs.retain(|seq| seen.insert(seq.name.to_ascii_lowercase()));
        }
        sanitize_ps2_anims(&mut seqs, &mesh.skeleton);
        notes.push(format!(
            "attached PS2 UT99 PSA `{}` ({} sequences)",
            pp.file_name().and_then(|s| s.to_str()).unwrap_or("psa"),
            seqs.len()
        ));
        animations.extend(seqs);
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
        } else if let (Some(parent), Some(fname)) = (
            std::path::absolute(p)?.parent(),
            p.file_name().and_then(|s| s.to_str()),
        ) {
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
        // Find the first 4-part (or 3-part, e.g. FCommandoSkins `daco1/daco2/daco4`)
        // UT99 skin prefix in the `.utx`.
        let mut tex_names: Vec<(usize, String)> = pkg
            .exports
            .iter()
            .enumerate()
            .filter(|(_, e)| export_class_name(&pkg, e).eq_ignore_ascii_case("Texture"))
            .map(|(i, e)| (i, e.object_name.clone()))
            .collect();
        tex_names.sort_by(|a, b| a.1.cmp(&b.1));
        let find_base = |require_slot3: bool| -> Option<String> {
            tex_names.iter().find_map(|(_, nm)| {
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
                (has2 && has4 && (!require_slot3 || has3)).then(|| base.to_string())
            })
        };
        let base_opt = find_base(true).or_else(|| find_base(false));
        if let Some(base) = base_opt {
            for slot in 0..n_slots {
                let target_num = slot + 1;
                let exact = format!("{base}{target_num}");
                let fallback1 = format!("{base}1");
                let exp_idx = tex_names
                    .iter()
                    .find(|(_, x)| x.eq_ignore_ascii_case(&exact))
                    .or_else(|| {
                        tex_names
                            .iter()
                            .find(|(_, x)| x.to_ascii_lowercase().starts_with(&exact))
                    })
                    .or_else(|| {
                        // 3-part UT99 skins (e.g. FCommandoSkins `daco1/2/4`) omit `<base>3`;
                        // reuse `<base>1` for arms/upper-body slot 2.
                        tex_names
                            .iter()
                            .find(|(_, x)| x.eq_ignore_ascii_case(&fallback1))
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
            if closure.textures.iter().all(Option::is_none) {
                notes.push(format!(
                    "could not decode UT99 skin set `{base}` from `{}`",
                    resolved_p.display()
                ));
                continue;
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
        (
            "Crouch",
            &["Duck", "DuckStill", "DuckWlkL", "DuckWlkS", "Crouch"],
        ),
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

/// Horizontal direction the body falls in during `seq`: the whole mesh's
/// centre moves from the first frame to the last (pawn space, unit length).
fn death_fall_dir(rig: &Rig<'_>, seq: &IrAnimSequence) -> Option<[f32; 2]> {
    if seq.num_frames < 2 {
        return None;
    }
    let centre = |frame: f32| {
        let pts = rig.skin_pawn(&rig.globals_at(Some(seq), frame), 2);
        let n = pts.len().max(1) as f32;
        let s = pts.iter().fold([0.0f32; 3], |a, &p| add(a, p));
        [s[0] / n, s[1] / n]
    };
    let a = centre(0.0);
    let b = centre((seq.num_frames - 1) as f32);
    let d = [b[0] - a[0], b[1] - a[1]];
    let l = (d[0] * d[0] + d[1] * d[1]).sqrt();
    (l > 1e-3).then(|| [d[0] / l, d[1] / l])
}

/// Copy UT99's own death clips into UT2004's directional death slots
/// (`DeathF`, `DeathB`, `DeathL`, `DeathR`). Each slot gets the UT99 death
/// whose fall points closest to the stock clip's fall, each clip used once
/// while there are enough. The decapitation (`Dead4`) and female foot-gib
/// (`Dead5`) deaths are left out unless nothing else is left, since UT2004
/// spawns no head or foot gib with them. Returns `slot <- clip` labels.
pub(crate) fn map_ut99_deaths(character: &mut IrCharacter, stock: &IrCharacter) -> Vec<String> {
    const SLOTS: [&str; 4] = ["DeathF", "DeathB", "DeathL", "DeathR"];
    if SLOTS.iter().any(|s| {
        character
            .animations
            .iter()
            .any(|a| a.name.eq_ignore_ascii_case(s))
    }) {
        return Vec::new();
    }
    let stock_rig = Rig::new(&stock.mesh);
    let stock_dirs: Vec<Option<[f32; 2]>> = SLOTS
        .iter()
        .map(|s| {
            stock
                .animations
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(s))
                .and_then(|a| death_fall_dir(&stock_rig, a))
        })
        .collect();
    let is_death = |n: &str| {
        let l = n.to_ascii_lowercase();
        l.starts_with("dead") && l[4..].chars().next().is_some_and(|c| c.is_ascii_digit())
    };
    let rig = Rig::new(&character.mesh);
    let mut cands: Vec<(usize, [f32; 2], bool)> = character
        .animations
        .iter()
        .enumerate()
        .filter(|(_, a)| is_death(&a.name))
        .filter_map(|(i, a)| {
            let gib = matches!(a.name.to_ascii_lowercase().as_str(), "dead4" | "dead5");
            death_fall_dir(&rig, a).map(|d| (i, d, gib))
        })
        .collect();
    drop(rig);
    if cands.iter().filter(|c| !c.2).count() >= SLOTS.len() {
        cands.retain(|c| !c.2);
    }
    if cands.is_empty() {
        return Vec::new();
    }
    let mut pairs: Vec<(f32, usize, usize)> = Vec::new();
    for (si, sd) in stock_dirs.iter().enumerate() {
        let Some(sd) = sd else { continue };
        for (ci, (_, d, _)) in cands.iter().enumerate() {
            pairs.push((sd[0] * d[0] + sd[1] * d[1], si, ci));
        }
    }
    pairs.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut slot_clip: [Option<usize>; 4] = [None; 4];
    let mut used = vec![false; cands.len()];
    for &(_, si, ci) in &pairs {
        if slot_clip[si].is_none() && !used[ci] {
            slot_clip[si] = Some(ci);
            used[ci] = true;
        }
    }
    // Fewer deaths than slots: reuse the best-pointing one.
    for &(_, si, ci) in &pairs {
        if slot_clip[si].is_none() {
            slot_clip[si] = Some(ci);
        }
    }
    let mut labels = Vec::new();
    for (si, slot) in SLOTS.iter().enumerate() {
        if let Some(ci) = slot_clip[si] {
            let mut seq = character.animations[cands[ci].0].clone();
            labels.push(format!("{slot} <- {}", seq.name));
            seq.name = slot.to_string();
            character.animations.push(seq);
        }
    }
    labels
}

#[cfg(test)]
mod tests {
    use super::super::pose::Xf;
    use super::*;
    use crate::export::{psa::export_psa, psk::export_psk};
    use crate::ir::IrVertex;

    #[test]
    fn crouched_wave_yields_to_taller_narrow_walk() {
        // (height, spread): crouched Wave, then a taller narrower WalkSm.
        assert_eq!(
            pick_upright_candidate(&[(74.0, 87.0), (81.4, 48.7)]),
            Some(1)
        );
        // An already-upright Wave stays.
        assert_eq!(
            pick_upright_candidate(&[(81.0, 50.0), (82.0, 48.0)]),
            Some(0)
        );
        assert_eq!(pick_upright_candidate(&[]), None);
    }

    #[test]
    fn two_arm_pairs_are_split_but_a_single_arm_is_not() {
        let h = 100.0;
        // Upper arm z 60..80 at lat 15, neck-in at z 50..55, lower arm z 30..45.
        let mut two: Vec<(f32, f32)> = Vec::new();
        for k in 0..10 {
            two.push((60.0 + 2.0 * k as f32, 15.0));
            two.push((30.0 + 1.5 * k as f32, 15.0));
        }
        for k in 0..4 {
            two.push((50.0 + 1.0 * k as f32, 5.0));
        }
        let cut = lower_arm_pair_cut(&two, h).expect("neck found");
        assert!(cut > 50.0 && cut <= 60.0);

        let single: Vec<(f32, f32)> = (0..30).map(|k| (40.0 + k as f32, 14.0)).collect();
        assert_eq!(lower_arm_pair_cut(&single, h), None);

        // Sparse low-poly UE1 single arm with an empty vertical bin gap > 0.04*h.
        let mut sparse: Vec<(f32, f32)> = Vec::new();
        for k in 0..10 {
            sparse.push((60.0 + 1.8 * k as f32, 14.0));
            sparse.push((30.0 + 1.8 * k as f32, 14.0));
        }
        assert_eq!(lower_arm_pair_cut(&sparse, h), None);
    }

    #[test]
    fn quadruped_barrel_detects_tcow_like_body_but_not_tall_humanoid() {
        let mut cow = vec![
            [-75.0, -75.0, 0.0],
            [75.0, 75.0, 200.0],
            [-70.0, -45.0, 70.0],
            [70.0, 45.0, 90.0],
        ];
        for i in 0..16 {
            cow.push([-10.0 + i as f32, -5.0, 60.0 + i as f32]);
        }
        assert!(is_quadruped_barrel(
            &cow,
            [-75.0, -75.0, 0.0],
            [75.0, 75.0, 200.0],
            0.0,
            200.0
        ));

        // Tall humanoid rotated 45 deg with wide arms (0.85h global XY span),
        // hands near waist height, and torso vertices in waist band still has narrow depth.
        let mut yaw_human = vec![[-85.0, -85.0, 140.0], [85.0, 85.0, 195.0]];
        for i in 0..20 {
            yaw_human.push([
                -8.0 + (i as f32) * 0.8,
                -6.0 + (i as f32) * 0.6,
                55.0 + i as f32,
            ]);
        }
        assert!(!is_quadruped_barrel(
            &yaw_human,
            [-85.0, -85.0, 0.0],
            [85.0, 85.0, 200.0],
            0.0,
            200.0
        ));
    }

    #[test]
    fn ps2_anim_sanitizer_replaces_nan_and_foreign_translations() {
        let mut skel = IrSkeleton::default();
        let mut root = IrBone::new("Bip01", -1);
        root.bind_translation = [0.0, 0.0, 10.0];
        let mut pelvis = IrBone::new("Bip01 Pelvis", 0);
        pelvis.bind_translation = [1.0, 2.0, 3.0];
        let mut spine = IrBone::new("Bip01 Spine", 1);
        spine.bind_translation = [16.99, 0.0, 0.0];
        skel.bones = vec![root, pelvis, spine];

        let mut seq = IrAnimSequence::new("DodgeB");
        let mut pel = IrBoneTrack::new(1);
        pel.translations = vec![[f32::NAN, 0.0, 0.0], [5.0, 5.0, 5.0]];
        pel.rotations = vec![[0.0; 4], [0.0, 0.0, 0.0, 1.0]];
        let mut sp = IrBoneTrack::new(2);
        sp.translations = vec![[5.93, 0.0, 0.0], [f32::NAN; 3]];
        sp.rotations = vec![[0.0, 0.0, 0.0, 1.0]; 2];
        seq.tracks = vec![pel, sp];
        let mut anims = vec![seq];

        sanitize_ps2_anims(&mut anims, &skel);
        let t = &anims[0].tracks;
        assert_eq!(t[0].translations[0], [1.0, 2.0, 3.0]); // NaN -> bind
        assert_eq!(t[0].translations[1], [5.0, 5.0, 5.0]); // pelvis keeps motion
        assert_eq!(t[0].rotations[0], [0.0, 0.0, 0.0, 1.0]); // degenerate -> bind
        assert!(t[1].translations.iter().all(|v| *v == [16.99, 0.0, 0.0]));
    }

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

    /// One-bone character whose clips slide the root to `dirs` (pawn XY).
    fn sliding_character(clips: &[(&str, [f32; 2])]) -> IrCharacter {
        let mut ch = IrCharacter::new("t");
        ch.skeleton.add_bone(IrBone::new("Root", -1));
        ch.mesh.skeleton = ch.skeleton.clone();
        for p in [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            ch.mesh.vertices.push(IrVertex {
                position: p,
                normal: [0.0, 0.0, 1.0],
                uv: [0.0, 0.0],
                influences: vec![IrInfluence {
                    bone: 0,
                    weight: 1.0,
                }],
            });
        }
        for &(name, d) in clips {
            let mut seq = IrAnimSequence::new(name);
            seq.rate = 10.0;
            seq.num_frames = 2;
            seq.tracks.push(IrBoneTrack {
                bone: 0,
                times: vec![0.0, 0.1],
                rotations: vec![[0.0, 0.0, 0.0, 1.0]; 2],
                translations: vec![[0.0; 3], [d[0] * 50.0, d[1] * 50.0, 0.0]],
                scales: Vec::new(),
            });
            ch.animations.push(seq);
        }
        ch
    }

    struct Ps2Files(PathBuf);

    impl Ps2Files {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("ut99-{label}-{}", std::process::id()));
            std::fs::create_dir(&dir).unwrap();
            let files = Self(dir);
            let mut mesh = sliding_character(&[]).mesh;
            mesh.indices = vec![0, 1, 2];
            files.write("ut_ps2_male.PSK", export_psk(&mesh, &[]).unwrap());
            files
        }

        fn write(&self, name: &str, bytes: Vec<u8>) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        }

        fn psa(&self, name: &str, clips: &[(&str, [f32; 2])]) -> PathBuf {
            let ch = sliding_character(clips);
            self.write(name, export_psa(&ch.skeleton, &ch.animations).unwrap())
        }
    }

    impl Drop for Ps2Files {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn skin_package(has_pixels: bool) -> Vec<u8> {
        use crate::binary::BinaryWriter;
        use crate::package::{
            compact_index::write_compact_index, primitives::write_fstring_compact,
        };

        // UE1 v68, three skin slots sharing either an empty texture or one RGBA pixel.
        let mut w = BinaryWriter::new();
        w.write_u32(crate::package::PACKAGE_FILE_TAG);
        for field in [68, 0, 5, 56, 3, 0, 1, 0] {
            w.write_i32(field);
        }
        w.write_bytes(&[0; 20]);
        for name in ["None", "Texture", "skin1", "skin2", "skin4"] {
            write_fstring_compact(&mut w, name);
            w.write_u32(0);
        }
        w.patch_bytes(32, &(w.position() as i32).to_le_bytes());
        w.write_bytes(&[0, 0, 0, 0, 0, 0, 1]); // Texture import
        let offset = w.position() as i32;
        w.write_bytes(&[0, u8::from(has_pixels)]); // None, mip count
        if has_pixels {
            w.write_i32(offset + 11);
            w.write_bytes(&[4, 10, 20, 30, 255]);
            w.write_i32(1);
            w.write_i32(1);
            w.write_bytes(&[0, 0]);
        }
        let size = w.position() as i32 - offset;
        w.patch_bytes(24, &(w.position() as i32).to_le_bytes());
        for name in 2..=4 {
            w.write_bytes(&[0x81, 0, 0, 0, 0, 0, name]);
            w.write_u32(0);
            write_compact_index(&mut w, size);
            write_compact_index(&mut w, offset);
        }
        w.into_bytes()
    }

    #[test]
    fn bare_psk_finds_siblings_and_keeps_source_path() {
        // Give only the child a different working directory.
        if std::env::var_os("UT99_BARE_PSK_TEST").is_none() {
            let files = Ps2Files::new("bare");
            files.psa("ut_ps2_male.PSA", &[("RunLg", [1.0, 0.0])]);
            files.write("Skin.UTX", skin_package(true));
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg(std::thread::current().name().unwrap())
                .env("UT99_BARE_PSK_TEST", "1")
                .env_remove("UNREALIZER_UT99_PS2_DIR")
                .env("HOME", &files.0)
                .current_dir(&files.0)
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let psk = Path::new("ut_ps2_male.PSK");
        let bundle = load_ut99_source(psk, None, &["skin.utx".into()], None).unwrap();
        let dotted = load_ut99_source(Path::new("./ut_ps2_male.PSK"), None, &[], None).unwrap();
        assert_eq!(
            bundle.closure.character.animations,
            dotted.closure.character.animations
        );
        assert!(bundle
            .closure
            .character
            .animations
            .iter()
            .any(|a| a.name == "RunF"));
        assert!(bundle.closure.textures[0].is_some());
        assert!(
            matches!(bundle.closure.source, CharacterSource::Ue1Package { path, .. } if path == "ut_ps2_male.PSK")
        );
        assert!(find_ps2_reference_pair("Soldier", Path::new("BotPack.u"), &[]).is_some());
    }

    #[test]
    fn unreadable_skin_falls_through_to_next_package() {
        let files = Ps2Files::new("skins");
        let bad = files.write("empty.utx", skin_package(false));
        let good = files.write("valid.utx", skin_package(true));
        let bundle =
            load_ut99_source(&files.0.join("ut_ps2_male.PSK"), None, &[bad, good], None).unwrap();
        assert!(bundle
            .notes
            .iter()
            .any(|n| n.contains("could not decode") && n.contains("empty.utx")));
        assert!(bundle
            .notes
            .iter()
            .any(|n| n.contains("applied UT99 skin set") && n.contains("valid.utx")));
        assert_eq!(bundle.closure.textures[0].as_ref().unwrap().name, "skin1");
    }

    fn pc_triangle() -> IrCharacter {
        let mut ch = sliding_character(&[("RunLg", [0.0; 2])]);
        ch.mesh.vertices[2].position[2] = 1.0;
        ch.mesh.indices = vec![0, 1, 2];
        ch.mesh.morph_sequences.push(crate::ir::IrMorphSequence {
            name: "RunLg".into(),
            start_frame: 0,
            num_frames: 1,
            rate: 10.0,
        });
        ch
    }

    #[test]
    fn unmapped_psa_errors_only_when_explicit() {
        let files = Ps2Files::new("unmapped");
        let mut ch = pc_triangle();
        let psk = files.write("ut_ps2_male.PSK", export_psk(&ch.mesh, &[]).unwrap());
        let mut unrelated = IrSkeleton::new();
        unrelated.add_bone(IrBone::new("Unrelated", -1));
        let psa = files.write(
            "ut_ps2_male.PSA",
            export_psa(&unrelated, &ch.animations).unwrap(),
        );
        let good = files.psa("idle.psa", &[("StillSmFr", [0.0; 2])]);
        let err = load_ut99_source(&psk, None, &[good, psa.clone()], None)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("ut_ps2_male.PSA") && err.contains("ut_ps2_male.PSK"));
        let bundle = load_ut99_source(&psk, None, &[], None).unwrap();
        assert!(bundle.closure.character.animations.is_empty());
        assert!(bundle.notes.iter().any(|n| n.contains("ut_ps2_male.PSA")));
        assert!(transfer_ps2_rig_to_pc_ut99(&mut ch, &psk, &psa).is_none());
        assert_eq!(ch.mesh.morph_sequences.len(), 1);
    }

    #[test]
    fn ps2_weight_ties_keep_lowest_bone_indices() {
        let files = Ps2Files::new("weights");
        // One material uses 3D matching, three use UV matching.
        for slots in [1, 3] {
            let mut ch = pc_triangle();
            for i in 1..5 {
                ch.skeleton.add_bone(IrBone::new(format!("Joint{i}"), 0));
            }
            ch.sync_mesh_skeleton();
            let triangle = std::mem::take(&mut ch.mesh.vertices);
            ch.mesh.indices.clear();
            for slot in 0..slots {
                ch.mesh.sections.push(crate::ir::IrMeshSection {
                    material_index: slot as i32,
                    first_index: 3 * slot,
                    index_count: 3,
                });
                for mut v in triangle.clone() {
                    v.uv = [v.position[0], v.position[1]];
                    v.position[0] += 2.0 * slot as f32;
                    v.influences = (0..5)
                        .rev()
                        .map(|bone| IrInfluence { bone, weight: 0.2 })
                        .collect();
                    ch.mesh.indices.push(ch.mesh.vertices.len() as u32);
                    ch.mesh.vertices.push(v);
                }
            }
            let psk = files.write("mesh.psk", export_psk(&ch.mesh, &[]).unwrap());
            let psa = files.write(
                "mesh.psa",
                export_psa(&ch.skeleton, &ch.animations).unwrap(),
            );
            transfer_ps2_rig_to_pc_ut99(&mut ch, &psk, &psa).unwrap();
            for v in ch.mesh.vertices {
                assert_eq!(
                    v.influences,
                    [0, 1, 2, 3].map(|bone| IrInfluence { bone, weight: 0.25 })
                );
            }
        }
    }

    #[test]
    fn explicit_psas_merge_in_order_and_replace_sibling() {
        let files = Ps2Files::new("merge");
        let psk = files.0.join("ut_ps2_male.PSK");
        files.psa("ut_ps2_male.PSA", &[("Duck", [0.0; 2])]);
        let a = files.psa(
            "idle.psa",
            &[("StillSmFr", [0.0; 2]), ("Shared", [1.0, 0.0])],
        );
        let b = files.psa("run.PSA", &[("RunLg", [1.0, 0.0]), ("SHARED", [2.0, 0.0])]);
        for (paths, first) in [([a.clone(), b.clone()], 50.0), ([b, a], 100.0)] {
            let bundle = load_ut99_source(&psk, None, &paths, None).unwrap();
            let clips = bundle.closure.character.animations;
            for name in ["Idle_Rest", "RunF"] {
                assert!(clips.iter().any(|a| a.name == name));
            }
            assert!(!clips.iter().any(|a| a.name == "Duck"));
            let mut shared = clips
                .iter()
                .filter(|a| a.name.eq_ignore_ascii_case("Shared"));
            assert_eq!(shared.next().unwrap().tracks[0].translations[1][0], first);
            assert!(shared.next().is_none());
        }
    }

    #[test]
    fn standing_crouch_prefers_still_clips() {
        let mut clips = sliding_character(&[
            ("DuckWlkL", [1.0, 0.0]),
            ("DuckStill", [0.1, 0.0]),
            ("Duck", [0.0; 2]),
        ])
        .animations;
        for expected in [0.0, 5.0, 50.0] {
            let mut mapped = clips.clone();
            alias_ut99_ut2004_slots(&mut mapped);
            let motion =
                |name| mapped.iter().find(|a| a.name == name).unwrap().tracks[0].translations[1][0];
            assert_eq!(motion("Crouch"), expected);
            assert_eq!(motion("CrouchF"), 50.0);
            clips.pop();
        }
    }

    #[test]
    fn ut99_deaths_fill_slots_by_fall_direction() {
        let stock = sliding_character(&[
            ("DeathF", [1.0, 0.0]),
            ("DeathB", [-1.0, 0.0]),
            ("DeathL", [0.0, -1.0]),
            ("DeathR", [0.0, 1.0]),
        ]);
        let mut ch = sliding_character(&[
            ("Dead1", [-0.9, 0.1]),
            ("Dead2", [0.1, 0.95]),
            ("Dead3", [0.95, -0.1]),
            ("Dead4", [1.0, 0.0]),
            ("Dead7", [0.0, -1.0]),
            ("DeathEnd", [1.0, 0.0]),
        ]);
        let labels = map_ut99_deaths(&mut ch, &stock);
        assert_eq!(
            labels,
            [
                "DeathF <- Dead3",
                "DeathB <- Dead1",
                "DeathL <- Dead7",
                "DeathR <- Dead2"
            ]
        );
        // Slots already filled are left alone.
        assert!(map_ut99_deaths(&mut ch, &stock).is_empty());
    }

    /// PC vertex-mesh positions at absolute mesh frame `frame_idx`.
    fn pc_frame(mesh: &crate::ir::IrSkeletalMesh, frame_idx: usize) -> Vec<V3> {
        let mut pts: Vec<V3> = mesh.vertices.iter().map(|v| v.position).collect();
        if frame_idx > 0 {
            if let Some(mt) = mesh.morph_targets.get(frame_idx - 1) {
                for (p, d) in pts.iter_mut().zip(&mt.position_deltas) {
                    *p = add(*p, *d);
                }
            }
        }
        pts
    }

    /// Similarity `(s, R, t)` mapping `src` onto `dst` (least squares).
    fn fit_similarity(src: &[V3], dst: &[V3]) -> (f32, [[f32; 3]; 3], V3) {
        let n = src.len().max(1) as f32;
        let cs = scale(src.iter().fold([0.0; 3], |a, &p| add(a, p)), 1.0 / n);
        let cd = scale(dst.iter().fold([0.0; 3], |a, &p| add(a, p)), 1.0 / n);
        let ss: f32 = src.iter().map(|&p| dot(sub(p, cs), sub(p, cs))).sum();
        let sd: f32 = dst.iter().map(|&p| dot(sub(p, cd), sub(p, cd))).sum();
        let mut s = (sd / ss.max(1e-9)).sqrt();
        let mut rt = (
            [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            [0.0; 3],
        );
        for _ in 0..4 {
            let pairs: Vec<(V3, V3, f32)> = src
                .iter()
                .zip(dst)
                .map(|(&p, &q)| (scale(sub(p, cs), s), sub(q, cd), 1.0))
                .collect();
            rt = fit_rigid_horn(&pairs).expect("horn");
            // Optimal scale for the fixed rotation.
            let (mut num, mut den) = (0.0f32, 0.0f32);
            for (&p, &q) in src.iter().zip(dst) {
                let rp = mat3_mul_v3(&rt.0, sub(p, cs));
                num += dot(rp, sub(q, cd));
                den += dot(rp, rp);
            }
            s = num / den.max(1e-9);
        }
        let t = sub(cd, scale(mat3_mul_v3(&rt.0, cs), s));
        (s, rt.0, t)
    }

    fn stats(errs: &mut [f32]) -> (f32, f32, f32) {
        if errs.is_empty() {
            return (0.0, 0.0, 0.0);
        }
        let mean = errs.iter().sum::<f32>() / errs.len() as f32;
        errs.sort_by(|a, b| a.total_cmp(b));
        let p95 = errs[((errs.len() - 1) as f32 * 0.95) as usize];
        (mean, p95, *errs.last().unwrap())
    }

    /// How closely Epic's PS2 skeletal animations, played on the ported PC
    /// mesh, follow the original PC vertex animation of the same sequence.
    /// Needs `UNREALIZER_UT99_SYS` (UT99 System folder) and
    /// `UNREALIZER_UT99_PS2_DIR` (Epic's PS2 `.PSK`/`.PSA` files).
    #[test]
    #[ignore]
    fn bench_ps2_anims_vs_pc_vertex_anims() {
        use crate::assets::ue1;
        let sys =
            PathBuf::from(std::env::var_os("UNREALIZER_UT99_SYS").expect("UNREALIZER_UT99_SYS"));
        let only = std::env::var("UNREALIZER_BENCH_ONLY").ok();
        let chars = [
            ("Soldier", "BotPack.u"),
            ("SGirl", "BotPack.u"),
            ("Commando", "BotPack.u"),
            ("FCommando", "BotPack.u"),
            ("Boss", "BotPack.u"),
            ("TSkM", "epiccustommodels.u"),
        ];
        for (name, pkg_name) in chars {
            if only
                .as_deref()
                .is_some_and(|o| !o.eq_ignore_ascii_case(name))
            {
                continue;
            }
            let pkg_path = sys.join(pkg_name);
            let bytes = std::fs::read(&pkg_path).expect("read pkg");
            let pkg = Package::parse(&bytes).expect("parse pkg");
            let export = ue1::find_vertex_mesh(&pkg, Some(name)).expect("mesh");
            let pc = ue1::read_vertex_mesh_export(&pkg, export, &bytes).expect("read mesh");
            let Some((psk, psa)) = find_ps2_reference_pair(name, &pkg_path, &[]) else {
                println!("\n## {name}: no PS2 pair found");
                continue;
            };
            let mut ch = IrCharacter::new(name);
            ch.skeleton = pc.skeleton.clone();
            ch.mesh = pc.clone();
            ch.sync_mesh_skeleton();

            // Default port path: PC moves solved onto the PS2 rig. Same
            // vertices, same frames, same space, so no fitting is needed.
            let mut baked = ch.clone();
            let bnote = bake_pc_moves_onto_ps2_rig(&mut baked, &psk);
            println!(
                "\n## {name}: {}",
                bnote.as_deref().unwrap_or("PC-MOVES BAKE FAILED")
            );
            if bnote.is_some() {
                let rig = Rig::new(&baked.mesh);
                let mut all = Vec::new();
                let mut worst = (0.0f32, String::new(), 0usize);
                for s in &pc.morph_sequences {
                    let Some(a) = baked
                        .animations
                        .iter()
                        .find(|a| a.name.eq_ignore_ascii_case(&s.name))
                    else {
                        if !s.name.eq_ignore_ascii_case("All") {
                            println!("  missing baked sequence {}", s.name);
                        }
                        continue;
                    };
                    for f in 0..s.num_frames as usize {
                        let pcf = pc_frame(&pc, s.start_frame as usize + f);
                        let got = rig.skin_mesh(&rig.globals_at(Some(a), f as f32), 1);
                        for (q, p) in pcf.iter().zip(&got) {
                            let d = len(sub(*p, *q));
                            if d > worst.0 {
                                worst = (d, s.name.clone(), f);
                            }
                            all.push(d);
                        }
                    }
                }
                let (m, p95, mx) = stats(&mut all);
                println!(
                    "[pc-moves] mean {m:.3} / p95 {p95:.3} / max {mx:.3} UU (worst {}[{}])",
                    worst.1, worst.2
                );
            }
            if std::env::var_os("UNREALIZER_BENCH_PC_ONLY").is_some() {
                continue;
            }
            let note = transfer_ps2_rig_to_pc_ut99(&mut ch, &psk, &psa);
            println!(
                "\n## {name} ({} verts, PS2 {}): {}",
                pc.vertices.len(),
                psk.file_name().unwrap().to_string_lossy(),
                note.as_deref().unwrap_or("TRANSFER FAILED")
            );
            if note.is_none() {
                continue;
            }
            assert_eq!(ch.mesh.vertices.len(), pc.vertices.len());

            // Pair every PC sequence with the PS2 clip of the same name.
            let find_anim = |n: &str| {
                let l = n.to_ascii_lowercase();
                ch.animations.iter().find(|a| {
                    let al = a.name.to_ascii_lowercase();
                    al == l || al == format!("{l}l")
                })
            };
            let mut pairs = Vec::new();
            let mut pc_only = Vec::new();
            for s in &pc.morph_sequences {
                match find_anim(&s.name) {
                    Some(a) => pairs.push((s.clone(), a)),
                    None => pc_only.push(format!("{}({})", s.name, s.num_frames)),
                }
            }
            let ps2_only: Vec<String> = ch
                .animations
                .iter()
                .filter(|a| !pairs.iter().any(|(_, b)| std::ptr::eq(*b, *a)))
                .map(|a| a.name.clone())
                .collect();
            let zs: Vec<f32> = pc.vertices.iter().map(|v| v.position[2]).collect();
            let h = zs.iter().cloned().fold(f32::MIN, f32::max)
                - zs.iter().cloned().fold(f32::MAX, f32::min);

            // Mode "port": the ported mesh as built. Mode "exact-bind": the
            // same weights, but each vertex's bind position solved so the
            // primary PS2 frame reproduces the PC frame exactly; what is left
            // is pure motion difference between the PS2 and PC clips.
            let primary = if name == "Boss" {
                "Taunt1"
            } else {
                "StillSmFr"
            };
            let (ppc, pps2) = pairs
                .iter()
                .find(|(s, _)| s.name.eq_ignore_ascii_case(primary))
                .map(|(s, a)| (s.clone(), *a))
                .expect("primary pair");
            let port_rig = Rig::new(&ch.mesh);
            let g0 = port_rig.globals_at(Some(pps2), 0.0);
            let pc0 = pc_frame(&pc, ppc.start_frame as usize);
            let ps0 = port_rig.skin_mesh(&g0, 1);
            let (s0, r0, t0) = fit_similarity(&ps0, &pc0);
            let mirrored: Vec<V3> = ps0.iter().map(|p| [-p[0], p[1], p[2]]).collect();
            let (sm, rm, tm) = fit_similarity(&mirrored, &pc0);
            let resid = |src: &[V3], s: f32, r: &[[f32; 3]; 3], t: V3| {
                src.iter()
                    .zip(&pc0)
                    .map(|(p, q)| len(sub(add(scale(mat3_mul_v3(r, *p), s), t), *q)))
                    .sum::<f32>()
                    / src.len() as f32
            };
            println!(
                "PC height {h:.1} UU; primary {primary} frame 0, port shape vs PC: mean {:.2} UU (mirrored fit {:.2})",
                resid(&ps0, s0, &r0, t0),
                resid(&mirrored, sm, &rm, tm)
            );
            let mut exact = ch.mesh.clone();
            {
                let skin: Vec<Xf> = g0
                    .iter()
                    .zip(&port_rig.bind_inv)
                    .map(|(g, bi)| g.mul(bi))
                    .collect();
                let rt = [
                    [r0[0][0], r0[1][0], r0[2][0]],
                    [r0[0][1], r0[1][1], r0[2][1]],
                    [r0[0][2], r0[1][2], r0[2][2]],
                ];
                for (v, q) in exact.vertices.iter_mut().zip(&pc0) {
                    let target = scale(mat3_mul_v3(&rt, sub(*q, t0)), 1.0 / s0);
                    let mut a = [[0.0f32; 3]; 3];
                    let mut b = [0.0f32; 3];
                    let mut ws = 0.0;
                    for inf in &v.influences {
                        let x = &skin[inf.bone as usize];
                        let o = x.apply([0.0; 3]);
                        for k in 0..3 {
                            let mut e = [0.0; 3];
                            e[k] = 1.0;
                            let c = sub(x.apply(e), o);
                            for row in 0..3 {
                                a[row][k] += inf.weight * c[row];
                            }
                        }
                        b = add(b, scale(o, inf.weight));
                        ws += inf.weight;
                    }
                    if ws < 1e-6 {
                        v.position = target;
                        continue;
                    }
                    for row in a.iter_mut() {
                        for c in row.iter_mut() {
                            *c /= ws;
                        }
                    }
                    b = scale(b, 1.0 / ws);
                    let y = sub(target, b);
                    // Cramer's rule.
                    let det = |m: &[[f32; 3]; 3]| {
                        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
                            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
                            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
                    };
                    let d = det(&a);
                    if d.abs() < 1e-6 {
                        continue;
                    }
                    let mut x = [0.0; 3];
                    for k in 0..3 {
                        let mut m = a;
                        for row in 0..3 {
                            m[row][k] = y[row];
                        }
                        x[k] = det(&m) / d;
                    }
                    v.position = x;
                }
            }
            let exact_rig = Rig::new(&exact);
            let verbose = std::env::var_os("UNREALIZER_BENCH_VERBOSE").is_some();
            for (mode, rig) in [("port", &port_rig), ("exact-bind", &exact_rig)] {
                let xf = |p: V3| add(scale(mat3_mul_v3(&r0, p), s0), t0);
                let pose = |a: &IrAnimSequence, frame: f32| -> Vec<V3> {
                    rig.skin_mesh(&rig.globals_at(Some(a), frame), 1)
                        .into_iter()
                        .map(xf)
                        .collect()
                };
                if verbose {
                    println!(
                        "[{mode}] {:<10} {:<10} {:>4} {:>4} | {:>6} {:>6} {:>6} | {:>6} {:>6} {:>6}",
                        "PC seq", "PS2 seq", "PCfr", "P2fr", "mean", "p95", "max", "bMean", "bP95", "bMax"
                    );
                }
                let mut all_e = Vec::new();
                let mut all_b = Vec::new();
                let mut worst = (0.0f32, String::new());
                for (s, a) in &pairs {
                    let nf = s.num_frames.max(1) as usize;
                    let n2 = a.num_frames.max(1) as usize;
                    let ps2_frames: Vec<Vec<V3>> = (0..n2).map(|k| pose(a, k as f32)).collect();
                    let mut e = Vec::new();
                    let mut eb = Vec::new();
                    for f in 0..nf {
                        let ph = if nf > 1 {
                            f as f32 / (nf - 1) as f32
                        } else {
                            0.0
                        };
                        let pcf = pc_frame(&pc, s.start_frame as usize + f);
                        let psf = pose(a, ph * (n2 as f32 - 1.0));
                        let d: Vec<f32> = pcf
                            .iter()
                            .zip(&psf)
                            .map(|(q, p)| len(sub(*p, *q)))
                            .collect();
                        if let Ok(dir) = std::env::var("UNREALIZER_BENCH_DUMP") {
                            if mode == "exact-bind" && (f == nf / 2) {
                                let fmt = |v: &[V3]| {
                                    v.iter()
                                        .map(|p| format!("{:.2},{:.2},{:.2}", p[0], p[1], p[2]))
                                        .collect::<Vec<_>>()
                                        .join(";")
                                };
                                let idx: Vec<String> =
                                    pc.indices.iter().map(|i| i.to_string()).collect();
                                let _ = std::fs::write(
                                    format!("{dir}/{name}_{}.txt", s.name),
                                    format!("{}\n{}\n{}\n", idx.join(","), fmt(&pcf), fmt(&psf)),
                                );
                            }
                        }
                        e.extend_from_slice(&d);
                        let best = ps2_frames
                            .iter()
                            .map(|pf| {
                                let d: Vec<f32> =
                                    pcf.iter().zip(pf).map(|(q, p)| len(sub(*p, *q))).collect();
                                (d.iter().sum::<f32>(), d)
                            })
                            .min_by(|x, y| x.0.total_cmp(&y.0))
                            .unwrap()
                            .1;
                        eb.extend(best);
                    }
                    all_e.extend_from_slice(&e);
                    all_b.extend_from_slice(&eb);
                    let (m, p95, mx) = stats(&mut e);
                    let (bm, bp, bx) = stats(&mut eb);
                    if mx > worst.0 {
                        worst = (mx, s.name.clone());
                    }
                    if verbose {
                        println!(
                            "[{mode}] {:<10} {:<10} {nf:>4} {n2:>4} | {m:>6.2} {p95:>6.2} {mx:>6.2} | {bm:>6.2} {bp:>6.2} {bx:>6.2}",
                            s.name, a.name
                        );
                    }
                }
                let (m, p95, mx) = stats(&mut all_e);
                let (bm, bp, bx) = stats(&mut all_b);
                println!(
                    "[{mode}] {} shared seqs: same-phase {m:.2}/{p95:.2}/{mx:.2} UU ({:.1}%/{:.1}%/{:.1}% H), best-timing {bm:.2}/{bp:.2}/{bx:.2}, worst seq {}",
                    pairs.len(),
                    100.0 * m / h,
                    100.0 * p95 / h,
                    100.0 * mx / h,
                    worst.1
                );
            }
            println!(
                "PC-only sequences ({}): {}",
                pc_only.len(),
                pc_only.join(" ")
            );
            println!(
                "PS2-only clips ({}): {}",
                ps2_only.len(),
                ps2_only.join(" ")
            );
        }
    }
}
