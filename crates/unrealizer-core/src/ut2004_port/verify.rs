// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Built-in mathematical proof verifier for UT2004 character ports.
//!
//! Folds the core mathematical checks of `ut2004-port-check` directly into
//! `unrealizer-core` so every port is verified against live stock UT2004
//! measurements rather than hard-coded numbers:
//! - Standing height vs stock target (`Idle_Rifle` / `Idle_Rest`)
//! - Ground contact (`floor_z` on idle + grounded movement loops)
//! - Weapon hold alignment (`Bone_weapon` / right hand & support left hand)
//! - Vehicle seat pose fit (`Vehicle_Driving` joints relative to pelvis/height)
//! - Animation slot coverage, quaternion continuity (`0` flips), and loop seams
//! - Binary `FMeshMaterial.TextureIndex` identity routing (`0..N-1`)
//! - Static retail 3369 import safety (catches OldUnreal-only `PlayerSounds2` leaks)

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::assets::common::export_class_name;
use crate::assets::ue2;
use crate::error::{ParseError, Result};
use crate::ir::IrAnimSequence;
use crate::package::{ObjectRef, Package};

use super::calibrate::{audit_quat_continuity, default_loop_sequences};
use super::pose::{bounds, dot, floor_z, len, qrot, sub, Rig};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
    Skip,
}

impl CheckStatus {
    pub fn worst(self, other: Self) -> Self {
        use CheckStatus::*;
        match (self, other) {
            (Fail, _) | (_, Fail) => Fail,
            (Warn, _) | (_, Warn) => Warn,
            (Pass, _) | (_, Pass) => Pass,
            (Skip, Skip) => Skip,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckItem {
    pub name: String,
    pub status: CheckStatus,
    pub summary: String,
    pub details: serde_json::Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct PortVerifyReport {
    pub subject: String,
    pub stock_reference: String,
    pub overall: CheckStatus,
    pub checks: Vec<CheckItem>,
}

impl PortVerifyReport {
    pub fn from_checks(subject: String, stock_reference: String, checks: Vec<CheckItem>) -> Self {
        let overall = checks
            .iter()
            .fold(CheckStatus::Skip, |acc, c| acc.worst(c.status));
        PortVerifyReport {
            subject,
            stock_reference,
            overall,
            checks,
        }
    }

    pub fn has_failures(&self) -> bool {
        self.overall == CheckStatus::Fail
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct VerifyThresholds {
    /// Allowed height deviation as a fraction of stock height (default 0.08 = ±8%).
    pub height_warn_frac: f32,
    pub height_fail_frac: f32,
    /// Allowed idle floor Z delta in UU (default 3.0 warn / 6.0 fail).
    pub idle_floor_warn_uu: f32,
    pub idle_floor_fail_uu: f32,
    /// Allowed moving-cycle floor Z delta in UU (default 6.0 warn / 10.0 fail).
    pub move_floor_warn_uu: f32,
    pub move_floor_fail_uu: f32,
    /// Allowed weapon hand position delta as fraction of height (0.06 / 0.12).
    pub weapon_hand_warn_frac: f32,
    pub weapon_hand_fail_frac: f32,
    /// Minimum cosine of the barrel and full socket rotation errors vs stock.
    pub weapon_barrel_warn_dot: f32,
    pub weapon_barrel_fail_dot: f32,
    /// Stock's `righthand` alias points the barrel down weapon bone -Z.
    pub barrel_axis: [f32; 3],
    /// Allowed vehicle seat joint delta as fraction of height (0.06 / 0.12).
    pub vehicle_warn_frac: f32,
    pub vehicle_fail_frac: f32,
    /// Allowed `RunF` planted-foot speed deviation from UT2004's `440 UU/s` run speed.
    pub foot_slide_warn_uu_s: f32,
    pub foot_slide_fail_uu_s: f32,
}

impl Default for VerifyThresholds {
    fn default() -> Self {
        VerifyThresholds {
            height_warn_frac: 0.08,
            height_fail_frac: 0.16,
            idle_floor_warn_uu: 3.0,
            idle_floor_fail_uu: 6.0,
            move_floor_warn_uu: 6.0,
            move_floor_fail_uu: 10.0,
            weapon_hand_warn_frac: 0.06,
            weapon_hand_fail_frac: 0.12,
            weapon_barrel_warn_dot: 0.90,
            weapon_barrel_fail_dot: 0.70,
            barrel_axis: [0.0, 0.0, -1.0],
            vehicle_warn_frac: 0.06,
            vehicle_fail_frac: 0.12,
            foot_slide_warn_uu_s: 160.0,
            foot_slide_fail_uu_s: 320.0,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MeshMaterialIssue {
    pub mesh: String,
    pub texture_count: usize,
    pub indices: Vec<i32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MaterialRoutingAudit {
    pub meshes_checked: usize,
    pub broken_meshes: Vec<MeshMaterialIssue>,
}

/// Check material indices for out-of-range references and the all-zero
/// routing bug in multi-texture meshes compiled by `ucc make`.
pub fn verify_skeletal_mesh_materials(pkg_bytes: &[u8]) -> Result<MaterialRoutingAudit> {
    let pkg = Package::parse(pkg_bytes)?;
    let mut meshes_checked = 0usize;
    let mut broken_meshes = Vec::new();

    for export in &pkg.exports {
        if !export_class_name(&pkg, export).eq_ignore_ascii_case("SkeletalMesh") {
            continue;
        }
        let (tex_count, mats) = ue2::skeletal_mesh_material_offsets(&pkg, export, pkg_bytes)
            .map_err(|err| ParseError::InvalidData {
                offset: export.serial_offset.max(0) as u64,
                message: format!("{}: cannot read mesh materials: {err}", export.object_name),
            })?;
        meshes_checked += 1;
        if mats
            .iter()
            .any(|&(_, _, idx)| idx < 0 || idx as usize >= tex_count)
            || (mats.len() >= 2 && tex_count >= 2 && mats.iter().all(|&(_, _, idx)| idx == 0))
        {
            broken_meshes.push(MeshMaterialIssue {
                mesh: export.object_name.clone(),
                texture_count: tex_count,
                indices: mats.iter().map(|&(_, _, idx)| idx).collect(),
            });
        }
    }

    Ok(MaterialRoutingAudit {
        meshes_checked,
        broken_meshes,
    })
}

/// OldUnreal 3374-only packages that do not exist in retail UT2004 3369 and
/// silently break package loading on retail clients.
const OLDUNREAL_ONLY_PACKAGES: &[&str] = &["playersounds2"];

#[derive(Debug, Clone, Serialize)]
pub struct ImportAudit {
    pub imported_packages: Vec<String>,
    pub missing_packages: Vec<String>,
    pub oldunreal_only_packages: Vec<String>,
}

impl ImportAudit {
    pub fn is_clean(&self) -> bool {
        self.missing_packages.is_empty() && self.oldunreal_only_packages.is_empty()
    }
}

/// Extract the top-level imported package names from a compiled UE2 package
/// and verify every import exists in `stock_packages` or `pack_packages` and
/// does not reference known OldUnreal-3374-only packages (e.g. `PlayerSounds2`).
pub fn check_retail_3369_imports(
    pkg_bytes: &[u8],
    stock_packages_lower: &HashSet<String>,
    pack_packages_lower: &HashSet<String>,
) -> Result<ImportAudit> {
    let pkg = Package::parse(pkg_bytes)?;
    let mut top_pkgs = HashSet::new();

    for (idx, imp) in pkg.imports.iter().enumerate() {
        let mut cur_idx = idx;
        let mut root_name = imp.object_name.clone();
        let mut guard = 0usize;
        while let ObjectRef::Import(parent) = pkg.imports[cur_idx].outer {
            let Some(p) = pkg.imports.get(parent as usize) else {
                break;
            };
            root_name = p.object_name.clone();
            cur_idx = parent as usize;
            guard += 1;
            if guard > 32 {
                break;
            }
        }
        if matches!(pkg.imports[cur_idx].outer, ObjectRef::Null)
            && pkg.imports[cur_idx]
                .class_name
                .eq_ignore_ascii_case("Package")
        {
            top_pkgs.insert(root_name);
        }
    }

    let mut imported_packages: Vec<String> = top_pkgs.into_iter().collect();
    imported_packages.sort();

    let mut missing_packages = Vec::new();
    let mut oldunreal_only_packages = Vec::new();
    for name in &imported_packages {
        let lower = name.to_ascii_lowercase();
        if OLDUNREAL_ONLY_PACKAGES.contains(&lower.as_str()) {
            oldunreal_only_packages.push(name.clone());
        } else if !stock_packages_lower.is_empty()
            && !stock_packages_lower.contains(&lower)
            && !pack_packages_lower.contains(&lower)
        {
            missing_packages.push(name.clone());
        }
    }

    Ok(ImportAudit {
        imported_packages,
        missing_packages,
        oldunreal_only_packages,
    })
}

/// Scan standard UT2004 content folders (`System`, `Animations`, `Textures`,
/// `Sounds`, `StaticMeshes`) to collect lowercase package stems.
pub fn discover_install_packages(ut2004_root: &Path) -> HashSet<String> {
    package_stems(
        ["System", "Animations", "Textures", "Sounds", "StaticMeshes"]
            .map(|folder| ut2004_root.join(folder)),
    )
}

fn package_stems(dirs: impl IntoIterator<Item = PathBuf>) -> HashSet<String> {
    let mut stems = HashSet::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
                continue;
            };
            if matches!(
                ext.to_ascii_lowercase().as_str(),
                "u" | "ukx" | "utx" | "uax" | "usx"
            ) && path.is_file()
            {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    stems.insert(stem.to_ascii_lowercase());
                }
            }
        }
    }
    stems
}

fn find_anim<'a>(anims: &'a [IrAnimSequence], name: &str) -> Option<&'a IrAnimSequence> {
    anims.iter().find(|a| a.name.eq_ignore_ascii_case(name))
}

pub(super) const GROUNDED_MOVES: &[&str] = &[
    "RunF", "RunB", "RunL", "RunR", "WalkF", "WalkB", "WalkL", "WalkR", "CrouchF", "CrouchB",
    "CrouchL", "CrouchR", "TurnL", "TurnR",
];

// Constant tracks can declare arbitrarily many frames in a tiny package.
const MAX_CLIP_FRAMES: i32 = 100_000;

/// Compare a posed character rig + animations mathematically against a stock
/// UT2004 reference rig + animations.
pub fn verify_character_against_stock(
    subject_name: &str,
    subject_rig: &Rig<'_>,
    subject_anims: &[IrAnimSequence],
    stock_name: &str,
    stock_rig: &Rig<'_>,
    stock_anims: &[IrAnimSequence],
    thresholds: &VerifyThresholds,
) -> PortVerifyReport {
    let mut checks = Vec::new();

    if let Some(seq) = subject_anims
        .iter()
        .chain(stock_anims)
        .find(|s| s.num_frames > MAX_CLIP_FRAMES)
    {
        checks.push(CheckItem {
            name: "animations".into(),
            status: CheckStatus::Fail,
            summary: format!("{} declares too many frames ({})", seq.name, seq.num_frames),
            details: serde_json::json!({"max_frames": MAX_CLIP_FRAMES}),
        });
        return PortVerifyReport::from_checks(subject_name.into(), stock_name.into(), checks);
    }

    // 1. Standing height & idle floor check.
    let idle_slot = if find_anim(subject_anims, "Idle_Rifle").is_some()
        && find_anim(stock_anims, "Idle_Rifle").is_some()
    {
        "Idle_Rifle"
    } else {
        "Idle_Rest"
    };
    let subj_idle = find_anim(subject_anims, idle_slot);
    let stock_idle = find_anim(stock_anims, idle_slot);

    let subj_pts = subject_rig.skin_pawn(&subject_rig.globals_at(subj_idle, 0.0), 1);
    let stock_pts = stock_rig.skin_pawn(&stock_rig.globals_at(stock_idle, 0.0), 1);
    let (_, subj_hi) = bounds(&subj_pts);
    let (_, stock_hi) = bounds(&stock_pts);
    let subj_floor = floor_z(&subj_pts);
    let stock_floor = floor_z(&stock_pts);
    let subj_h = (subj_hi[2] - subj_floor).max(1e-3);
    let stock_h = (stock_hi[2] - stock_floor).max(1e-3);

    let h_frac = ((subj_h - stock_h) / stock_h).abs();
    let h_status = if h_frac > thresholds.height_fail_frac {
        CheckStatus::Fail
    } else if h_frac > thresholds.height_warn_frac {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    };
    checks.push(CheckItem {
        name: "scale".into(),
        status: h_status,
        summary: format!(
            "{idle_slot} height {subj_h:.2} UU vs stock {stock_h:.2} UU ({:+.1}%)",
            (subj_h - stock_h) / stock_h * 100.0
        ),
        details: serde_json::json!({
            "slot": idle_slot,
            "subject_height_uu": subj_h,
            "stock_height_uu": stock_h,
            "delta_pct": (subj_h - stock_h) / stock_h * 100.0,
        }),
    });

    // 2. Ground contact (idle + grounded movement loops).
    let idle_floor_err = (subj_floor - stock_floor).abs();
    let mut worst_move_err = 0.0f32;
    let mut worst_move_slot: Option<String> = None;
    for &slot in GROUNDED_MOVES {
        let Some(seq) = find_anim(subject_anims, slot) else {
            continue;
        };
        let frames = seq.num_frames.max(1) as usize;
        let mut min_z = f32::MAX;
        for f in 0..frames {
            let pts = subject_rig.skin_pawn(&subject_rig.globals_at(Some(seq), f as f32), 1);
            min_z = min_z.min(floor_z(&pts));
        }
        if min_z.is_finite() {
            let err = (min_z - stock_floor).abs();
            if err > worst_move_err {
                worst_move_err = err;
                worst_move_slot = Some(slot.to_string());
            }
        }
    }
    let ground_status = if idle_floor_err > thresholds.idle_floor_fail_uu
        || worst_move_err > thresholds.move_floor_fail_uu
    {
        CheckStatus::Fail
    } else if idle_floor_err > thresholds.idle_floor_warn_uu
        || worst_move_err > thresholds.move_floor_warn_uu
    {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    };
    checks.push(CheckItem {
        name: "ground".into(),
        status: ground_status,
        summary: format!(
            "idle floor {subj_floor:.2} vs stock {stock_floor:.2} (delta {idle_floor_err:.2} UU); worst move delta {worst_move_err:.2} UU"
        ),
        details: serde_json::json!({
            "subject_idle_floor_z": subj_floor,
            "stock_idle_floor_z": stock_floor,
            "idle_floor_delta_uu": idle_floor_err,
            "worst_move_delta_uu": worst_move_err,
            "worst_move_slot": worst_move_slot,
        }),
    });

    // 3. Weapon grip alignment (Idle_Rifle).
    checks.push(check_weapon_grip(
        subject_rig,
        subject_anims,
        subj_h,
        stock_rig,
        stock_anims,
        stock_h,
        thresholds,
    ));

    // 4. Vehicle seat pose fit (Vehicle_Driving).
    checks.push(check_vehicle_seat(
        subject_rig,
        subject_anims,
        subj_h,
        stock_rig,
        stock_anims,
        stock_h,
        thresholds,
    ));

    // 5. Animation continuity, loop seams & core slot coverage.
    checks.push(check_animation_hygiene(subject_anims));

    // 6. Locomotion foot-slide check (planted foot speed during RunF vs UT2004 440 UU/s).
    checks.push(check_foot_slide(
        subject_rig,
        subject_anims,
        stock_rig,
        stock_anims,
        thresholds,
    ));

    PortVerifyReport::from_checks(subject_name.to_string(), stock_name.to_string(), checks)
}

const PELVIS_NAMES: &[&str] = &["Bip01 Pelvis", "b_Hips", "pelvis", "Bip01"];
const WEAPON_NAMES: &[&str] = &[
    "ut_righthand",
    "Bone_weapon",
    "b_RightWeapon",
    "weaponbone",
    "weapon",
];

/// Classify a bone name into `(part, side)` across common rig naming schemes
/// (3ds Max Biped `Bip01 R Hand`, UT3 `b_RightHand`, UC2 `nf_b_hand_R` /
/// `sk_b_hand_R`, Mixamo `RightHand`, UE4/5 `hand_r`). Helper, roll, twist,
/// finger, toe, and face bones return `None`.
pub(crate) fn classify_bone(name: &str) -> Option<(&'static str, char)> {
    let n = name.to_ascii_lowercase();
    if [
        "ik", "roll", "twist", "finger", "thumb", "index", "middle", "ring", "pinky", "toe", "nub",
        "end", "jaw", "eye", "brow", "lip",
    ]
    .iter()
    .any(|x| n.contains(x))
    {
        return None;
    }
    // UC2 Nali (`K_Nali.ukx`): smaller secondary lower arms `b_armBL_*` /
    // `b_armBR_*` must not collide with the main `b_armAL_*` / `b_armAR_*`.
    if ["armbl", "armbr", "armb_"].iter().any(|x| n.contains(x)) {
        return None;
    }
    let toks: Vec<&str> = n
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    // Unreal II Neban: `NeBan RHand`, `NeBan LForeArm` (side glued to part).
    let glued = |c: char| {
        toks.iter().any(|t| {
            t.strip_prefix(c).is_some_and(|rest| {
                [
                    "hand", "forearm", "upperarm", "clavicle", "thigh", "calf", "foot",
                ]
                .iter()
                .any(|p| rest.starts_with(p))
            })
        })
    };
    // UC2 Nali: `b_armAL_*`, `b_legL_*`, `b_footL` (side glued to part).
    let nali = |names: [&str; 3]| toks.iter().any(|t| names.contains(t));
    let side = if n.contains("left")
        || glued('l')
        || nali(["armal", "legl", "footl"])
        || toks.contains(&"l")
        || n.ends_with("_l")
        || n.starts_with("l_")
    {
        'l'
    } else if n.contains("right")
        || glued('r')
        || nali(["armar", "legr", "footr"])
        || toks.contains(&"r")
        || n.ends_with("_r")
        || n.starts_with("r_")
    {
        'r'
    } else {
        'c'
    };
    let part = if n.contains("forearm")
        || n.contains("lowerarm")
        || n.contains("armlower")
        || n.contains("elbow")
        || n.contains("armal_lower")
        || n.contains("armar_lower")
    {
        "elbow"
    } else if n.contains("hand") || n.contains("wrist") {
        "hand"
    } else if n.contains("calf")
        || n.contains("knee")
        || n.contains("shin")
        || n.contains("lowerleg")
        || n.contains("leglower")
        || (n.contains("leg")
            && !n.contains("upper")
            && !n.contains("upleg")
            && !n.contains("thigh")
            && !n.contains("cannon"))
    {
        "knee"
    } else if n.contains("foot") || n.contains("ankle") {
        "foot"
    } else if n.contains("pelvis") || n.contains("hips") || n == "hip" || n == "b_hip" {
        "pelvis"
    } else if n.contains("head") {
        "head"
    } else {
        return None;
    };
    Some((part, side))
}

/// Best guess whether a character is female, from its name (UT99 `SGirl`,
/// `FCommando`, `TFemale*`; UC2 heroines; anything with "fem"/"girl"/"woman")
/// or UC2's female `nf_b_*` skeleton.
pub(crate) fn guess_female(name: &str, skeleton: &crate::ir::IrSkeleton) -> bool {
    let n = name.to_ascii_lowercase();
    skeleton
        .bones
        .iter()
        .any(|b| b.name.to_ascii_lowercase().starts_with("nf_b_"))
        || [
            "fem",
            "female",
            "girl",
            "woman",
            "fcommando",
            "ariel",
            "kana",
            "lauren",
            "aida",
            "hebeny",
            "jester",
            "visse",
            "akasha",
        ]
        .iter()
        .any(|k| n.contains(k))
}

pub(crate) fn find_joint(rig: &Rig<'_>, role: &str) -> Option<usize> {
    if role == "weapon" {
        return rig
            .bone_any(WEAPON_NAMES)
            .or_else(|| find_joint(rig, "rhand"));
    }
    if role == "pelvis" {
        return rig
            .mesh
            .skeleton
            .bones
            .iter()
            .position(|b| classify_bone(&b.name) == Some(("pelvis", 'c')))
            .or_else(|| rig.bone_any(PELVIS_NAMES));
    }
    let (part, side) = match role {
        "head" => ("head", 'c'),
        r if r.len() >= 2 => {
            let side = r.chars().next()?;
            (&r[1..], side)
        }
        _ => return None,
    };
    // Collect all candidate bones matching `(part, side)` and prefer real
    // skinned / non-leaf-alias bones over appended zero-weight aliases (e.g.
    // UT3 appended `lhand`/`rhand`/`lfarm`/`rfarm`).
    let mut best: Option<(usize, u8)> = None;
    for (idx, b) in rig.mesh.skeleton.bones.iter().enumerate() {
        if !classify_bone(&b.name).is_some_and(|(p, s)| p == part && (s == side || side == 'c')) {
            continue;
        }
        let has_children = rig.parents.contains(&(idx as i32));
        let has_weights = rig.mesh.vertices.iter().any(|v| {
            v.influences
                .iter()
                .any(|inf| inf.bone as usize == idx && inf.weight > 0.01)
        });
        let score = (u8::from(has_weights) * 2) + u8::from(has_children);
        if best.is_none_or(|(_, s)| score > s) {
            best = Some((idx, score));
        }
    }
    best.map(|(i, _)| i)
}

pub(crate) fn same_rig_family(a: &Rig<'_>, b: &Rig<'_>) -> bool {
    let names = |r: &Rig<'_>| -> HashSet<String> {
        r.mesh
            .skeleton
            .bones
            .iter()
            .map(|x| x.name.to_ascii_lowercase())
            .collect()
    };
    let (x, y) = (names(a), names(b));
    let denom = x.len().min(y.len()).max(1);
    x.intersection(&y).count() * 10 >= denom * 7
}

/// The barrel direction alone cannot detect twist around the barrel.
pub(super) fn weapon_orientation(subject: [f32; 4], stock: [f32; 4], axis: [f32; 3]) -> (f32, f32) {
    let barrel = dot(qrot(subject, axis), qrot(stock, axis)).clamp(-1.0, 1.0);
    (barrel, super::pose::qangle_deg(subject, stock))
}

fn check_weapon_grip(
    subject_rig: &Rig<'_>,
    subject_anims: &[IrAnimSequence],
    subj_h: f32,
    stock_rig: &Rig<'_>,
    stock_anims: &[IrAnimSequence],
    stock_h: f32,
    thresholds: &VerifyThresholds,
) -> CheckItem {
    let (Some(s_seq), Some(r_seq)) = (
        find_anim(subject_anims, "Idle_Rifle"),
        find_anim(stock_anims, "Idle_Rifle"),
    ) else {
        let msg = if subject_anims.is_empty() {
            "no animations loaded on subject (pass --anim Pkg.Set or --search <dir>)"
        } else {
            "Idle_Rifle missing on subject or stock reference"
        };
        return CheckItem {
            name: "weapons".into(),
            status: if subject_anims.is_empty() {
                CheckStatus::Skip
            } else {
                CheckStatus::Warn
            },
            summary: msg.into(),
            details: serde_json::json!({"no_animations": subject_anims.is_empty()}),
        };
    };

    let (Some(s_pelvis), Some(r_pelvis), Some(s_rh), Some(r_rh)) = (
        find_joint(subject_rig, "pelvis"),
        find_joint(stock_rig, "pelvis"),
        find_joint(subject_rig, "rhand"),
        find_joint(stock_rig, "rhand"),
    ) else {
        return CheckItem {
            name: "weapons".into(),
            status: CheckStatus::Skip,
            summary: "pelvis or right-hand bone names not recognized".into(),
            details: serde_json::json!({}),
        };
    };

    let sg = subject_rig.globals_at(Some(s_seq), 0.0);
    let rg = stock_rig.globals_at(Some(r_seq), 0.0);

    let s_rel = super::pose::scale(
        sub(
            subject_rig.bone_pawn(&sg, s_rh),
            subject_rig.bone_pawn(&sg, s_pelvis),
        ),
        1.0 / subj_h,
    );
    let r_rel = super::pose::scale(
        sub(
            stock_rig.bone_pawn(&rg, r_rh),
            stock_rig.bone_pawn(&rg, r_pelvis),
        ),
        1.0 / stock_h,
    );
    let rhand_frac = len(sub(s_rel, r_rel));

    let same_family = same_rig_family(subject_rig, stock_rig);
    let socket = subject_rig.bone_any(WEAPON_NAMES).and_then(|sw| {
        let name = &subject_rig.mesh.skeleton.bones[sw].name;
        if !same_family
            && !name.eq_ignore_ascii_case("ut_righthand")
            && !name.eq_ignore_ascii_case("Bone_weapon")
        {
            return None;
        }
        let rw = stock_rig.bone_any(WEAPON_NAMES)?;
        let (barrel, degrees) = weapon_orientation(
            subject_rig.bone_rot_pawn(&sg, sw),
            stock_rig.bone_rot_pawn(&rg, rw),
            thresholds.barrel_axis,
        );
        let palm = sub(
            subject_rig.bone_pawn(&sg, sw),
            subject_rig.bone_pawn(&sg, s_rh),
        );
        let reference = sub(stock_rig.bone_pawn(&rg, rw), stock_rig.bone_pawn(&rg, r_rh));
        let delta = len(sub(
            super::pose::scale(palm, 1.0 / subj_h),
            super::pose::scale(reference, 1.0 / stock_h),
        ));
        Some((barrel, degrees, delta))
    });

    let offsets = [rhand_frac, socket.map_or(0.0, |(_, _, d)| d)];
    let mut status = if offsets
        .iter()
        .any(|&d| !d.is_finite() || d > thresholds.weapon_hand_fail_frac)
    {
        CheckStatus::Fail
    } else if offsets
        .iter()
        .any(|&d| d > thresholds.weapon_hand_warn_frac)
    {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    };
    let barrel_txt = if let Some((barrel_dot, degrees, socket_frac)) = socket {
        let alignment = barrel_dot.min(degrees.to_radians().cos());
        if !barrel_dot.is_finite()
            || !degrees.is_finite()
            || alignment < thresholds.weapon_barrel_fail_dot
        {
            status = CheckStatus::Fail;
        } else if alignment < thresholds.weapon_barrel_warn_dot {
            status = status.worst(CheckStatus::Warn);
        }
        format!(", socket delta {:.1}%, barrel dot {barrel_dot:.3}, rotation error {degrees:.1} degrees", socket_frac * 100.0)
    } else {
        " (check socket aim in renders)".into()
    };
    CheckItem {
        name: "weapons".into(),
        status,
        summary: format!(
            "Idle_Rifle right-hand delta {:.1}% of height{barrel_txt}",
            rhand_frac * 100.0
        ),
        details: serde_json::json!({
            "rhand_delta_frac_height": rhand_frac,
            "socket_delta_frac_height": socket.map(|(_, _, d)| d),
            "barrel_dot": socket.map(|(dot, _, _)| dot),
            "weapon_rotation_deg": socket.map(|(_, degrees, _)| degrees),
            "same_rig_family": same_family,
        }),
    }
}

fn check_vehicle_seat(
    subject_rig: &Rig<'_>,
    subject_anims: &[IrAnimSequence],
    subj_h: f32,
    stock_rig: &Rig<'_>,
    stock_anims: &[IrAnimSequence],
    stock_h: f32,
    thresholds: &VerifyThresholds,
) -> CheckItem {
    if subject_anims.is_empty() {
        return CheckItem {
            name: "vehicles".into(),
            status: CheckStatus::Skip,
            summary: "no animations loaded on subject (cannot inspect Vehicle_Driving)".into(),
            details: serde_json::json!({"no_animations": true}),
        };
    }
    let Some(s_seq) = find_anim(subject_anims, "Vehicle_Driving") else {
        return CheckItem {
            name: "vehicles".into(),
            status: CheckStatus::Fail,
            summary: "missing Vehicle_Driving animation".into(),
            details: serde_json::json!({"missing": true}),
        };
    };
    let Some(r_seq) = find_anim(stock_anims, "Vehicle_Driving") else {
        return CheckItem {
            name: "vehicles".into(),
            status: CheckStatus::Skip,
            summary: "stock reference lacks Vehicle_Driving".into(),
            details: serde_json::json!({}),
        };
    };
    let (Some(sp), Some(rp)) = (
        find_joint(subject_rig, "pelvis"),
        find_joint(stock_rig, "pelvis"),
    ) else {
        return CheckItem {
            name: "vehicles".into(),
            status: CheckStatus::Skip,
            summary: "pelvis bone not recognized".into(),
            details: serde_json::json!({}),
        };
    };

    let sg = subject_rig.globals_at(Some(s_seq), 0.0);
    let rg = stock_rig.globals_at(Some(r_seq), 0.0);
    let s_pelv = subject_rig.bone_pawn(&sg, sp);
    let r_pelv = stock_rig.bone_pawn(&rg, rp);

    let roles = ["rhand", "lhand", "rknee", "lknee", "rfoot", "lfoot"];
    let mut sum_frac = 0.0f32;
    let mut count = 0usize;
    let mut worst_frac = 0.0f32;
    let mut worst_joint = String::new();
    let mut per_joint = serde_json::Map::new();
    for role in roles {
        if let (Some(sb), Some(rb)) = (find_joint(subject_rig, role), find_joint(stock_rig, role)) {
            let s_rel =
                super::pose::scale(sub(subject_rig.bone_pawn(&sg, sb), s_pelv), 1.0 / subj_h);
            let r_rel =
                super::pose::scale(sub(stock_rig.bone_pawn(&rg, rb), r_pelv), 1.0 / stock_h);
            let d = len(sub(s_rel, r_rel));
            if !d.is_finite() {
                return CheckItem {
                    name: "vehicles".into(),
                    status: CheckStatus::Fail,
                    summary: format!("Vehicle_Driving has a non-finite {role} delta"),
                    details: serde_json::json!({"worst_joint": role}),
                };
            }
            sum_frac += d;
            count += 1;
            per_joint.insert(role.into(), serde_json::json!(d));
            if d > worst_frac {
                worst_frac = d;
                worst_joint = role.to_string();
            }
        }
    }

    let mean_frac = if count > 0 {
        sum_frac / count as f32
    } else {
        0.0
    };
    let status = if count == 0 {
        CheckStatus::Skip
    } else if mean_frac > thresholds.vehicle_fail_frac {
        CheckStatus::Fail
    } else if mean_frac > thresholds.vehicle_warn_frac {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    };

    CheckItem {
        name: "vehicles".into(),
        status,
        summary: format!(
            "Vehicle_Driving mean joint delta {:.1}% (max {:.1}% on {worst_joint})",
            mean_frac * 100.0,
            worst_frac * 100.0
        ),
        details: serde_json::json!({
            "mean_delta_frac_height": mean_frac,
            "worst_joint": worst_joint,
            "worst_delta_frac_height": worst_frac,
            "per_joint": per_joint,
        }),
    }
}

const CORE_ANIM_SLOTS: &[&str] = &[
    "Idle_Rest",
    "Idle_Rifle",
    "RunF",
    "RunB",
    "RunL",
    "RunR",
    "WalkF",
    "Crouch",
    "CrouchF",
    "Jump_Takeoff",
    "Jump_Mid",
    "Jump_Land",
    "JumpF_Takeoff",
    "JumpF_Mid",
    "JumpF_Land",
    "JumpB_Takeoff",
    "JumpB_Mid",
    "JumpB_Land",
    "JumpL_Takeoff",
    "JumpL_Mid",
    "JumpL_Land",
    "JumpR_Takeoff",
    "JumpR_Mid",
    "JumpR_Land",
    "DodgeF",
    "DodgeB",
    "DodgeL",
    "DodgeR",
    "Vehicle_Driving",
];

fn check_animation_hygiene(anims: &[IrAnimSequence]) -> CheckItem {
    if anims.is_empty() {
        return CheckItem {
            name: "animations".into(),
            status: CheckStatus::Fail,
            summary:
                "no animations loaded (check embedded MeshAnimation or pass --anim / --search)"
                    .into(),
            details: serde_json::json!({
                "sequence_count": 0,
                "no_animations": true,
            }),
        };
    }
    let loops = default_loop_sequences();
    let quat = audit_quat_continuity(anims, &loops);
    let missing_core: Vec<&str> = CORE_ANIM_SLOTS
        .iter()
        .copied()
        .filter(|slot| find_anim(anims, slot).is_none())
        .collect();

    // The seam angle stays information only: a UE2 loop does not repeat its
    // first key, so stock clips differ by a whole step there.
    let status = if !missing_core.is_empty() || quat.non_unit_fixed > 0 {
        CheckStatus::Fail
    } else if quat.flips_found > 0 {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    };

    let mut summary = format!(
        "{} sequences, {} missing core slots, {} quat sign flips, max loop seam {:.1} deg",
        anims.len(),
        missing_core.len(),
        quat.flips_found,
        quat.max_seam_deg
    );
    if quat.non_unit_fixed > 0 {
        summary.push_str(&format!(", {} non-unit quats", quat.non_unit_fixed));
    }
    CheckItem {
        name: "animations".into(),
        status,
        summary,
        details: serde_json::json!({
            "sequence_count": anims.len(),
            "missing_core_slots": missing_core,
            "quat_flips_found": quat.flips_found,
            "non_unit_quats": quat.non_unit_fixed,
            "max_loop_seam_deg": quat.max_seam_deg,
            "worst_seam_sequence": quat.worst_seam_sequence,
        }),
    }
}

/// Measure the median backward ground speed (`-dX/dt` in pawn space, UU/s) of
/// the planted stance foot during `RunF` and compare it to UT2004's `440 UU/s`
/// pawn run speed. Catches frozen-foot loops ("moonwalking") and badly mistimed
/// run playback rates.
pub(crate) fn measure_planted_run_speed(
    rig: &Rig<'_>,
    seq: &IrAnimSequence,
) -> Option<(f32, usize)> {
    let n = seq.num_frames.max(0) as usize;
    if n < 4 || seq.num_frames > MAX_CLIP_FRAMES || seq.rate <= 0.001 {
        return None;
    }
    let lf = find_joint(rig, "lfoot")?;
    let rf = find_joint(rig, "rfoot")?;

    let mut lpos = Vec::with_capacity(n);
    let mut rpos = Vec::with_capacity(n);
    for f in 0..n {
        let g = rig.globals_at(Some(seq), f as f32);
        lpos.push(rig.bone_pawn(&g, lf));
        rpos.push(rig.bone_pawn(&g, rf));
    }
    let lmin_z = lpos.iter().map(|p| p[2]).fold(f32::INFINITY, f32::min);
    let rmin_z = rpos.iter().map(|p| p[2]).fold(f32::INFINITY, f32::min);

    let mut speeds = Vec::new();
    let plant_band = 3.0f32;
    for f in 0..n {
        let f_next = (f + 1) % n;
        let l_planted = lpos[f][2] <= lmin_z + plant_band && lpos[f_next][2] <= lmin_z + plant_band;
        let r_planted = rpos[f][2] <= rmin_z + plant_band && rpos[f_next][2] <= rmin_z + plant_band;
        // Prefer whichever foot is lower (true stance foot).
        if l_planted && (!r_planted || lpos[f][2] <= rpos[f][2]) {
            let v_back = -(lpos[f_next][0] - lpos[f][0]) * seq.rate;
            if v_back.is_finite() {
                speeds.push(v_back);
            }
        } else if r_planted {
            let v_back = -(rpos[f_next][0] - rpos[f][0]) * seq.rate;
            if v_back.is_finite() {
                speeds.push(v_back);
            }
        }
    }
    if speeds.is_empty() {
        return None;
    }
    speeds.sort_by(f32::total_cmp);
    let median = speeds[speeds.len() / 2];
    Some((median, speeds.len()))
}

fn check_foot_slide(
    subject_rig: &Rig<'_>,
    subject_anims: &[IrAnimSequence],
    stock_rig: &Rig<'_>,
    stock_anims: &[IrAnimSequence],
    thresholds: &VerifyThresholds,
) -> CheckItem {
    const UT2004_RUN_SPEED: f32 = 440.0;
    let Some(s_run) = find_anim(subject_anims, "RunF") else {
        return CheckItem {
            name: "foot_slide".into(),
            status: CheckStatus::Skip,
            summary: "RunF missing".into(),
            details: serde_json::json!({ "skipped": true }),
        };
    };
    let Some((subj_speed, sample_count)) = measure_planted_run_speed(subject_rig, s_run) else {
        return CheckItem {
            name: "foot_slide".into(),
            status: CheckStatus::Skip,
            summary: "RunF has too few frames or missing foot joints".into(),
            details: serde_json::json!({ "skipped": true }),
        };
    };
    let stock_speed = find_anim(stock_anims, "RunF")
        .and_then(|st| measure_planted_run_speed(stock_rig, st))
        .map(|(v, _)| v);

    let slide_err = (subj_speed - UT2004_RUN_SPEED).abs();
    let status = if subj_speed < 40.0 || slide_err > thresholds.foot_slide_fail_uu_s {
        CheckStatus::Fail
    } else if slide_err > thresholds.foot_slide_warn_uu_s {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    };

    let summary = match stock_speed {
        Some(st) => format!(
            "RunF planted foot {:.0} UU/s vs 440 UU/s target (slide {:.0} UU/s; stock {:.0} UU/s)",
            subj_speed, slide_err, st
        ),
        None => format!(
            "RunF planted foot {:.0} UU/s vs 440 UU/s target (slide {:.0} UU/s)",
            subj_speed, slide_err
        ),
    };

    CheckItem {
        name: "foot_slide".into(),
        status,
        summary,
        details: serde_json::json!({
            "planted_speed_uu_s": subj_speed,
            "target_speed_uu_s": UT2004_RUN_SPEED,
            "slide_error_uu_s": slide_err,
            "stock_planted_speed_uu_s": stock_speed,
            "stance_samples": sample_count,
        }),
    }
}

/// High-level package verifier: loads a built UT2004 character `.ukx`/`.u`,
/// resolves its embedded or external `MeshAnimation`, loads stock UT2004
/// `HumanMaleA.MercMaleD` as live baseline, and runs all geometric, binary
/// `FMeshMaterial`, and static retail 3369 import checks.
/// Load a compiled UT2004 character package (mesh plus its animation set,
/// following an external `MeshAnimation` reference through `Animations/` and
/// `System/`). Returns the character, the package bytes and the search dirs.
fn load_compiled_character(
    pkg_path: &Path,
    mesh_name: Option<&str>,
    anim_override: Option<&str>,
    ut2004_root: &Path,
    extra_search_dirs: &[PathBuf],
) -> Result<(crate::ir::IrCharacter, Vec<u8>, Vec<PathBuf>)> {
    let pkg_bytes = std::fs::read(pkg_path)?;
    let pkg = Package::parse(&pkg_bytes)?;
    let mut character = ue2::read_character_named(&pkg, &pkg_bytes, mesh_name)?;

    // Build search directories for resolving external MeshAnimation packages.
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Some(parent) = pkg_path.parent() {
        search_dirs.push(parent.to_path_buf());
        if let Some(grand) = parent.parent() {
            search_dirs.push(grand.join("Animations"));
            search_dirs.push(grand.join("System"));
        }
    }
    search_dirs.extend(extra_search_dirs.iter().cloned());
    search_dirs.push(ut2004_root.join("Animations"));
    search_dirs.push(ut2004_root.join("System"));

    let ext_ref = anim_override
        .map(String::from)
        .or_else(|| character.external_animation.clone());
    if character.animations.is_empty() {
        if let Some(ref set_ref) = ext_ref {
            if let Some((anim_pkg, anim_name)) = set_ref.split_once('.') {
                if let Some(found) = find_package_file(&search_dirs, anim_pkg) {
                    let ab = std::fs::read(&found)?;
                    let ap = Package::parse(&ab)?;
                    character.animations =
                        ue2::read_animation_set(&ap, &ab, anim_name, &character.skeleton)?;
                }
            }
        }
    }
    Ok((character, pkg_bytes, search_dirs))
}

/// Read a compiled port back and compare every animation frame with what was
/// written: per clip, the largest pawn-space joint position error (UU) and
/// joint orientation error (degrees) over all bones and frames. Catches any
/// precision `ucc`'s import, `COMPRESS=1` or `ANIM DIGEST` costs.
pub fn compare_compiled_to_ir(
    pkg_path: &Path,
    mesh_name: Option<&str>,
    ut2004_root: &Path,
    written: &crate::ir::IrCharacter,
) -> Result<CheckItem> {
    let (compiled, _, _) = load_compiled_character(pkg_path, mesh_name, None, ut2004_root, &[])?;
    compare_characters(&compiled, written)
}

fn compare_characters(
    compiled: &crate::ir::IrCharacter,
    written: &crate::ir::IrCharacter,
) -> Result<CheckItem> {
    let cb = &compiled.mesh.skeleton.bones;
    let wb = &written.mesh.skeleton.bones;
    for i in 0..cb.len().max(wb.len()) {
        let issue = match (cb.get(i), wb.get(i)) {
            (Some(c), Some(w))
                if c.name.eq_ignore_ascii_case(&w.name) && c.parent.max(0) == w.parent.max(0) =>
            {
                continue
            }
            (Some(c), Some(w)) => format!(
                "expected {} (parent {}), got {} (parent {})",
                w.name, w.parent, c.name, c.parent
            ),
            (None, Some(w)) => format!("missing {}", w.name),
            (Some(c), None) => format!("unexpected {}", c.name),
            (None, None) => unreachable!(),
        };
        return Ok(CheckItem {
            name: "compiled_roundtrip".into(),
            status: CheckStatus::Fail,
            summary: format!("bone {i}: {issue}"),
            details: serde_json::json!({"bone": i, "issue": issue}),
        });
    }
    let c_rig = Rig::new(&compiled.mesh);
    let w_rig = Rig::new(&written.mesh);
    let bones = wb.len();
    let mut per_clip = serde_json::Map::new();
    let (mut worst_pos, mut worst_deg) = (0.0f32, 0.0f32);
    let mut worst_clip = String::new();
    let mut missing = Vec::new();
    for w in &written.animations {
        let Some(c) = compiled
            .animations
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(&w.name))
        else {
            missing.push(w.name.clone());
            continue;
        };
        let n = c.num_frames.max(1);
        let m = w.num_frames.max(1);
        let (cl, wl) = ((n - 1) as f32, (m - 1) as f32);
        let (mut pos, mut deg) = (0.0f32, 0.0f32);
        // Compression can drop a peak between two surviving frames.
        let compiled_samples = (0..n).map(|f| (f as f32, wl * (f as f32 / cl.max(1.))));
        let written_samples =
            (0..if n == m { 0 } else { m }).map(|f| (cl * (f as f32 / wl.max(1.)), f as f32));
        for (cf, wf) in compiled_samples.chain(written_samples) {
            let cg = c_rig.globals_at(Some(c), cf);
            let wg = w_rig.globals_at(Some(w), wf);
            for b in 0..bones {
                pos = pos.max(len(sub(c_rig.bone_pawn(&cg, b), w_rig.bone_pawn(&wg, b))));
                deg = deg.max(super::pose::qangle_deg(
                    c_rig.bone_rot_pawn(&cg, b),
                    w_rig.bone_rot_pawn(&wg, b),
                ));
            }
        }
        per_clip.insert(
            w.name.clone(),
            serde_json::json!({"max_pos_uu": pos, "max_deg": deg, "frames": n, "written_frames": w.num_frames}),
        );
        if pos.max(deg * 0.1) > worst_pos.max(worst_deg * 0.1) {
            worst_clip = w.name.clone();
        }
        worst_pos = worst_pos.max(pos);
        worst_deg = worst_deg.max(deg);
    }
    let status = if !missing.is_empty() || worst_pos > 1.0 || worst_deg > 2.0 {
        CheckStatus::Fail
    } else if worst_pos > 0.5 || worst_deg > 1.0 {
        // Below this is ucc's own key rounding (measured 0.07-0.22 UU and
        // 0.09-0.38 deg on the 11-port matrix): invisible in game.
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    };
    Ok(CheckItem {
        name: "compiled_roundtrip".into(),
        status,
        summary: format!(
            "compiled vs written: max joint {worst_pos:.3} UU, {worst_deg:.3} deg (worst {worst_clip}); {} clip(s) missing",
            missing.len()
        ),
        details: serde_json::json!({"clips": per_clip, "missing": missing}),
    })
}

pub fn verify_package_against_install(
    pkg_path: &Path,
    mesh_name: Option<&str>,
    anim_override: Option<&str>,
    ut2004_root: &Path,
    extra_search_dirs: &[PathBuf],
) -> Result<PortVerifyReport> {
    verify_package_against_install_with_thresholds(
        pkg_path,
        mesh_name,
        anim_override,
        ut2004_root,
        extra_search_dirs,
        &VerifyThresholds::default(),
    )
}

pub fn verify_package_against_install_with_thresholds(
    pkg_path: &Path,
    mesh_name: Option<&str>,
    anim_override: Option<&str>,
    ut2004_root: &Path,
    extra_search_dirs: &[PathBuf],
    thresholds: &VerifyThresholds,
) -> Result<PortVerifyReport> {
    let (character, pkg_bytes, search_dirs) = load_compiled_character(
        pkg_path,
        mesh_name,
        anim_override,
        ut2004_root,
        extra_search_dirs,
    )?;

    // Pick best-matching stock archetype from the UT2004 install by shared bone
    // names, sex/species hint, and closest idle height.
    let (stock_label, stock_char) = pick_stock_archetype(ut2004_root, &character)?;

    let subj_rig = Rig::new(&character.mesh);
    let stock_rig = Rig::new(&stock_char.mesh);
    let mut report = verify_character_against_stock(
        &character.name,
        &subj_rig,
        &character.animations,
        &stock_label,
        &stock_rig,
        &stock_char.animations,
        thresholds,
    );

    // Binary FMeshMaterial routing check.
    let mat_audit = verify_skeletal_mesh_materials(&pkg_bytes)?;
    let mat_status = if mat_audit.broken_meshes.is_empty() {
        CheckStatus::Pass
    } else {
        CheckStatus::Fail
    };
    report.checks.push(CheckItem {
        name: "fmesh_materials".into(),
        status: mat_status,
        summary: if mat_audit.broken_meshes.is_empty() {
            format!(
                "{} SkeletalMesh export(s): all multi-material TextureIndex slots valid",
                mat_audit.meshes_checked
            )
        } else {
            format!(
                "{} mesh(es) have zeroed or out-of-range FMeshMaterial.TextureIndex values",
                mat_audit.broken_meshes.len()
            )
        },
        details: serde_json::to_value(&mat_audit).unwrap_or_default(),
    });

    // Retail 3369 static import check.
    let stock_stems = discover_install_packages(ut2004_root);
    let pack_stems = package_stems(search_dirs);
    let imp_audit = check_retail_3369_imports(&pkg_bytes, &stock_stems, &pack_stems)?;
    let imp_status = if !imp_audit.oldunreal_only_packages.is_empty() {
        CheckStatus::Fail
    } else if !imp_audit.missing_packages.is_empty() {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    };
    report.checks.push(CheckItem {
        name: "retail_3369_imports".into(),
        status: imp_status,
        summary: if imp_audit.is_clean() {
            format!(
                "{} package import(s), zero retail-3369 issues",
                imp_audit.imported_packages.len()
            )
        } else {
            format!(
                "missing={:?}, oldunreal_only={:?}",
                imp_audit.missing_packages, imp_audit.oldunreal_only_packages
            )
        },
        details: serde_json::to_value(&imp_audit).unwrap_or_default(),
    });

    Ok(PortVerifyReport::from_checks(
        report.subject,
        report.stock_reference,
        report.checks,
    ))
}

pub(crate) fn pick_stock_archetype(
    ut2004_root: &Path,
    subject: &crate::ir::IrCharacter,
) -> Result<(String, crate::ir::IrCharacter)> {
    // Representative stock UT2004 archetypes (male, female, Skaarj, Juggernaut, Bot).
    // Tuple: (file, mesh, is_female, is_skaarj, is_bot)
    const ARCHETYPES: &[(&str, &str, bool, bool, bool)] = &[
        ("HumanMaleA.ukx", "MercMaleD", false, false, false),
        ("HumanFemaleA.ukx", "MercFemaleA", true, false, false),
        ("SkaarjAnims.ukx", "Skaarj2", false, true, false),
        ("Jugg.ukx", "JuggMaleA", false, false, false),
        ("Bot.ukx", "BotA", false, false, true),
    ];

    let subj_lower = subject.name.to_ascii_lowercase();
    let subj_is_female = guess_female(&subject.name, &subject.skeleton);
    let subj_is_skaarj = ["skaarj", "krall", "bargest", "cerberus", "tosc"]
        .iter()
        .any(|k| subj_lower.contains(k));
    let subj_is_bot = [
        "bot", "xan", "corrupt", "liandri", "aspect", "torque", "matrix", "enigma",
    ]
    .iter()
    .any(|k| subj_lower.contains(k));

    let subj_bones: HashSet<String> = subject
        .skeleton
        .bones
        .iter()
        .map(|b| b.name.to_ascii_lowercase())
        .collect();
    let subj_rig = Rig::new(&subject.mesh);
    let subj_idle = find_anim(&subject.animations, "Idle_Rifle")
        .or_else(|| find_anim(&subject.animations, "Idle_Rest"));
    let subj_pts = subj_rig.skin_pawn(&subj_rig.globals_at(subj_idle, 0.0), 1);
    let (_, subj_hi) = bounds(&subj_pts);
    let subj_h = (subj_hi[2] - floor_z(&subj_pts)).max(1.0);

    let anim_dir = ut2004_root.join("Animations");
    let mut best: Option<(f32, String, crate::ir::IrCharacter)> = None;
    for &(file, mesh, is_female, is_skaarj, is_bot) in ARCHETYPES {
        if is_bot && !subj_is_bot {
            continue;
        }
        let path = anim_dir.join(file);
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(pkg) = Package::parse(&bytes) else {
            continue;
        };
        let Ok(ch) = ue2::read_character_named(&pkg, &bytes, Some(mesh)) else {
            continue;
        };
        let stock_bones: HashSet<String> = ch
            .skeleton
            .bones
            .iter()
            .map(|b| b.name.to_ascii_lowercase())
            .collect();
        let inter = subj_bones.intersection(&stock_bones).count() as f32;
        let denom = subj_bones.len().min(stock_bones.len()).max(1) as f32;

        let rig = Rig::new(&ch.mesh);
        let idle = find_anim(&ch.animations, "Idle_Rifle")
            .or_else(|| find_anim(&ch.animations, "Idle_Rest"));
        let pts = rig.skin_pawn(&rig.globals_at(idle, 0.0), 1);
        let (_, hi) = bounds(&pts);
        let h = (hi[2] - floor_z(&pts)).max(1.0);

        let mut score = (inter / denom) * 0.6 - ((subj_h - h).abs() / subj_h) * 0.5;
        if is_female == subj_is_female {
            score += 0.35;
        }
        if is_skaarj == subj_is_skaarj {
            score += if subj_is_skaarj { 0.55 } else { 0.30 };
        }
        if is_bot == subj_is_bot {
            score += 0.15;
        }
        let stem = file.strip_suffix(".ukx").unwrap_or(file);
        let label = format!("{stem}.{mesh}");
        if best.as_ref().is_none_or(|(bs, _, _)| score > *bs) {
            best = Some((score, label, ch));
        }
    }

    best.map(|(_, label, ch)| (label, ch)).ok_or_else(|| {
        ParseError::Unsupported(format!(
            "no stock UT2004 baseline packages found in {}",
            anim_dir.display()
        ))
    })
}

fn find_package_file(dirs: &[PathBuf], pkg_stem: &str) -> Option<PathBuf> {
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(pkg_stem))
                && p.extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "ukx" | "u"))
            {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{IrBone, IrInfluence, IrSkeletalMesh, IrVertex};
    use crate::ut2004_port::pose::Q_IDENTITY;

    fn material_package(second_index: i32, truncate: bool) -> Vec<u8> {
        use crate::binary::BinaryWriter;
        use crate::package::{
            compact_index::write_compact_index, fixtures::minimal_compact_package,
        };
        let mut bytes = minimal_compact_package(128, false, "SkeletalMesh", "Hero");
        let export_at = Package::parse(&bytes).unwrap().header.export_offset as usize;
        let export = bytes.split_off(export_at);
        let mut table = BinaryWriter::new();
        for i in 0..2 {
            let start = bytes.len();
            bytes.extend([0; 1 + 25 + 16]); // None, box and sphere
            bytes.extend(2i32.to_le_bytes());
            bytes.extend([0; 5]); // vertex count and empty verts
            bytes.extend([2, 0, 0]); // two texture refs
            bytes.extend([0; 36 + 4]); // placement and empty LOD arrays
            bytes.push(2);
            bytes.extend([0; 12]); // first material and second flags
            if i == 0 || !truncate {
                bytes.extend(second_index.to_le_bytes());
            }
            let mut entry = export[..export.len() - 1].to_vec();
            if i == 0 {
                entry[6] = 1; // Core, leaving Hero as the second export
            }
            table.write_bytes(&entry);
            write_compact_index(&mut table, (bytes.len() - start) as i32);
            write_compact_index(&mut table, start as i32);
        }
        let offset = bytes.len() as i32;
        bytes[20..24].copy_from_slice(&2i32.to_le_bytes());
        bytes[24..28].copy_from_slice(&offset.to_le_bytes());
        bytes.extend(table.into_bytes());
        bytes
    }

    #[test]
    fn material_audit_names_unreadable_export() {
        let err = verify_skeletal_mesh_materials(&material_package(1, true)).unwrap_err();
        assert!(err.to_string().contains("Hero"), "{err}");
    }

    #[test]
    fn material_audit_checks_signed_texture_indices() {
        for idx in [1, 2, -1] {
            let audit = verify_skeletal_mesh_materials(&material_package(idx, false)).unwrap();
            assert_eq!(audit.meshes_checked, 2);
            assert_eq!(audit.broken_meshes.is_empty(), idx == 1);
        }
    }

    #[test]
    fn pack_scan_only_accepts_package_files() {
        let dir = std::env::temp_dir().join(format!("verify-pack-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(dir.join("HeroSkins.utx")).unwrap();
        std::fs::write(dir.join("HeroSkins.txt"), []).unwrap();
        assert!(package_stems([dir.clone()]).is_empty());
        std::fs::write(dir.join("HeroSkins.ukx"), []).unwrap();
        assert!(package_stems([dir.clone()]).contains("heroskins"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pack_scan_includes_nested_mod_search_dir() {
        let root = std::env::temp_dir().join(format!("verify-install-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let dir = root.join("MyMod/Textures");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ModSkins.utx"), []).unwrap();
        assert!(!discover_install_packages(&root).contains("modskins"));
        assert!(package_stems([dir]).contains("modskins"));
        std::fs::remove_dir_all(root).unwrap();
    }

    fn clip(name: &str, x: &[f32]) -> IrAnimSequence {
        let mut seq = IrAnimSequence::new(name);
        seq.num_frames = x.len() as i32;
        let mut tr = crate::ir::IrBoneTrack::new(0);
        tr.times = (0..x.len()).map(|i| i as f32 / seq.rate).collect();
        tr.translations = x.iter().map(|&x| [x, 0., 0.]).collect();
        seq.tracks.push(tr);
        seq
    }

    #[test]
    fn compiled_comparison_rejects_missing_bone() {
        let mut ch = crate::ir::IrCharacter::new("Hero");
        ch.mesh.skeleton.add_bone(IrBone::new("Root", -1));
        ch.mesh.skeleton.add_bone(IrBone::new("Hand", 0));
        ch.mesh.skeleton.add_bone(IrBone::new("WeaponTip", 1));
        let mut compiled = ch.clone();
        compiled.mesh.skeleton.bones.pop();
        let result = compare_characters(&compiled, &ch).unwrap();
        assert_eq!(result.status, CheckStatus::Fail);
        assert!(result.summary.contains("WeaponTip"));
    }

    #[test]
    fn compiled_comparison_samples_missing_peak() {
        let mut ch = crate::ir::IrCharacter::new("Hero");
        ch.mesh.skeleton.add_bone(IrBone::new("Root", -1));
        ch.animations.push(clip("Attack", &[0., 30., 0.]));
        let mut compiled = ch.clone();
        compiled.animations[0] = clip("Attack", &[0., 0.]);
        compiled.animations[0].rate = 20.;
        let result = compare_characters(&compiled, &ch).unwrap();
        assert_eq!(result.status, CheckStatus::Fail);
        assert_eq!(result.details["clips"]["Attack"]["max_pos_uu"], 30.);
    }

    #[test]
    fn run_speed_rejects_excessive_frame_count() {
        let mut mesh = IrSkeletalMesh::new("Runner");
        for name in ["Bip01 L Foot", "Bip01 R Foot"] {
            mesh.skeleton.add_bone(IrBone::new(name, -1));
        }
        let mut run = clip("RunF", &[0.]);
        run.num_frames = MAX_CLIP_FRAMES + 1;
        let rig = Rig::new(&mesh);
        assert!(measure_planted_run_speed(&rig, &run).is_none());
        let report = verify_character_against_stock(
            "Runner",
            &rig,
            &[run],
            "Stock",
            &rig,
            &[],
            &VerifyThresholds::default(),
        );
        assert_eq!(report.overall, CheckStatus::Fail);
        assert!(report.checks[0].summary.contains("too many frames"));
    }

    #[test]
    fn directional_jumps_are_required() {
        let names = "Idle_Rest Idle_Rifle RunF RunB RunL RunR WalkF Crouch CrouchF Jump_Takeoff Jump_Mid Jump_Land DodgeF DodgeB DodgeL DodgeR Vehicle_Driving";
        let mut clips: Vec<_> = names.split_whitespace().map(IrAnimSequence::new).collect();
        let result = check_animation_hygiene(&clips);
        assert_eq!(result.status, CheckStatus::Fail);
        assert_eq!(
            result.details["missing_core_slots"]
                .as_array()
                .unwrap()
                .len(),
            12
        );
        for dir in ["F", "B", "L", "R"] {
            for phase in ["Takeoff", "Mid", "Land"] {
                clips.push(IrAnimSequence::new(format!("Jump{dir}_{phase}")));
            }
        }
        assert_eq!(check_animation_hygiene(&clips).status, CheckStatus::Pass);
    }

    #[test]
    fn invalid_quats_fail_and_seams_do_not() {
        let mut anims: Vec<_> = CORE_ANIM_SLOTS
            .iter()
            .map(|&n| clip(n, &[0., 0.]))
            .collect();
        assert_eq!(check_animation_hygiene(&anims).status, CheckStatus::Pass);
        let run = anims.iter_mut().find(|a| a.name == "RunF").unwrap();
        run.tracks[0].rotations = vec![Q_IDENTITY, [1., 0., 0., 0.]];
        assert_eq!(check_animation_hygiene(&anims).status, CheckStatus::Pass);
        for q in [[0.; 4], [f32::NAN; 4]] {
            anims.iter_mut().find(|a| a.name == "RunF").unwrap().tracks[0].rotations =
                vec![Q_IDENTITY, q];
            assert_eq!(check_animation_hygiene(&anims).status, CheckStatus::Fail);
        }
    }

    #[test]
    fn mixamo_knee_is_lower_leg() {
        let mut mesh = IrSkeletalMesh::new("Mixamo");
        for side in ["Left", "Right"] {
            for part in ["UpLeg", "Leg", "Foot"] {
                let name = format!("mixamorig:{side}{part}");
                let i = mesh.skeleton.bones.len() as i32;
                mesh.skeleton
                    .add_bone(IrBone::new(name, if part == "UpLeg" { -1 } else { i - 1 }));
            }
        }
        let rig = Rig::new(&mesh);
        assert_eq!(find_joint(&rig, "lknee"), Some(1));
        assert_eq!(find_joint(&rig, "rknee"), Some(4));
    }

    #[test]
    fn nonfinite_hand_fails_weapon_and_vehicle() {
        let mut mesh = IrSkeletalMesh::new("Hero");
        mesh.skeleton.add_bone(IrBone::new("Bip01 Pelvis", -1));
        mesh.skeleton.add_bone(IrBone::new("Bip01 R Hand", 0));
        let rig = Rig::new(&mesh);
        let settings = VerifyThresholds::default();
        for bad in [f32::NAN, f32::INFINITY] {
            let mut anims = [clip("Idle_Rifle", &[bad]), clip("Vehicle_Driving", &[bad])];
            for a in &mut anims {
                a.tracks[0].bone = 1;
            }
            let stock = [clip("Idle_Rifle", &[0.]), clip("Vehicle_Driving", &[0.])];
            for check in [check_weapon_grip, check_vehicle_seat] {
                let item = check(&rig, &anims, 92., &rig, &stock, 92., &settings);
                assert_eq!(item.status, CheckStatus::Fail, "{item:?}");
                assert!(item.summary.contains("hand"));
            }
        }
    }

    #[test]
    fn ground_check_is_independent_of_vertex_order() {
        let mut mesh = IrSkeletalMesh::new("Hero");
        mesh.skeleton.add_bone(IrBone::new("Bip01", -1));
        let anims = [clip("Idle_Rifle", &[0.; 2]), clip("RunF", &[0.; 2])];
        for order in [[0., -44., 48., -44.], [-44., 0., -44., 48.]] {
            mesh.vertices = order.map(|z| IrVertex::new([0., 0., z], [0.; 2])).into();
            let rig = Rig::new(&mesh);
            let report = verify_character_against_stock(
                "Hero",
                &rig,
                &anims,
                "Stock",
                &rig,
                &anims,
                &VerifyThresholds::default(),
            );
            let ground = report.checks.iter().find(|c| c.name == "ground").unwrap();
            assert_eq!(ground.status, CheckStatus::Pass);
            assert_eq!(ground.details["worst_move_delta_uu"], 0.);
        }
    }

    #[test]
    fn classify_bone_uc2_nali_primary_bones() {
        assert_eq!(classify_bone("b_hips"), Some(("pelvis", 'c')));
        assert_eq!(classify_bone("b_head"), Some(("head", 'c')));
        assert_eq!(classify_bone("b_legL_lower"), Some(("knee", 'l')));
        assert_eq!(classify_bone("b_legR_lower"), Some(("knee", 'r')));
        assert_eq!(classify_bone("b_footL"), Some(("foot", 'l')));
        assert_eq!(classify_bone("b_footR"), Some(("foot", 'r')));
        assert_eq!(classify_bone("b_armAL_lower"), Some(("elbow", 'l')));
        assert_eq!(classify_bone("b_armAR_lower"), Some(("elbow", 'r')));
        assert_eq!(classify_bone("b_armAL_hand"), Some(("hand", 'l')));
        assert_eq!(classify_bone("b_armAR_hand"), Some(("hand", 'r')));
        assert_eq!(classify_bone("b_armBL_hand"), None);
        assert_eq!(classify_bone("b_armBR_hand"), None);
        assert_eq!(classify_bone("b_legL_upper"), None);
    }

    #[test]
    fn classify_side_glued_to_part() {
        assert_eq!(classify_bone("NeBan RHand"), Some(("hand", 'r')));
        assert_eq!(classify_bone("NeBan LForeArm"), Some(("elbow", 'l')));
        assert_eq!(classify_bone("Bip01 L Hand"), Some(("hand", 'l')));
        assert_eq!(classify_bone("NeBan LFinger01"), None);
    }

    #[test]
    fn identical_rig_passes_all_geometric_checks() {
        let mut mesh = IrSkeletalMesh::new("StockClone");
        mesh.skeleton.bones.push(IrBone {
            name: "Bip01".into(),
            parent: -1,
            bind_translation: [0.0, 0.0, 48.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        mesh.skeleton.bones.push(IrBone {
            name: "Bip01 R Hand".into(),
            parent: 0,
            bind_translation: [15.0, 10.0, 5.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        mesh.skeleton.bones.push(IrBone {
            name: "Bone_weapon".into(),
            parent: 1,
            bind_translation: [5.0, 0.0, 0.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        for z in [-44.0, 48.0] {
            mesh.vertices.push(IrVertex {
                position: [0.0, 0.0, z],
                normal: [0.0, 0.0, 1.0],
                uv: [0.0, 0.0],
                influences: vec![IrInfluence {
                    bone: 0,
                    weight: 1.0,
                }],
            });
        }
        let anims: Vec<IrAnimSequence> = CORE_ANIM_SLOTS
            .iter()
            .map(|name| IrAnimSequence {
                name: (*name).into(),
                rate: 30.0,
                num_frames: 2,
                tracks: vec![],
                notifies: vec![],
                curves: Vec::new(),
            })
            .collect();
        let rig = Rig::new(&mesh);
        let report = verify_character_against_stock(
            "StockClone",
            &rig,
            &anims,
            "StockRef",
            &rig,
            &anims,
            &VerifyThresholds::default(),
        );
        assert_eq!(report.overall, CheckStatus::Pass, "{report:#?}");
    }

    #[test]
    fn foot_slide_passes_on_matched_stride_and_fails_on_frozen_feet() {
        let mut mesh = IrSkeletalMesh::new("StrideTest");
        mesh.skeleton.bones.push(IrBone {
            name: "Bip01".into(),
            parent: -1,
            bind_translation: [0.0, 0.0, 48.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        mesh.skeleton.bones.push(IrBone {
            name: "Bip01 L Foot".into(),
            parent: 0,
            bind_translation: [0.0, -8.0, -48.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        mesh.skeleton.bones.push(IrBone {
            name: "Bip01 R Foot".into(),
            parent: 0,
            bind_translation: [0.0, 8.0, -48.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        let rig = Rig::new(&mesh);
        let rate = 20.0f32;
        let frames = 8usize;
        let times: Vec<f32> = (0..frames).map(|f| f as f32 / rate).collect();

        // Matched stride: planted foot sweeps backward at 440 UU/s = 22 UU/frame @ 20 fps.
        let l_good = vec![
            [33.0, -8.0, -48.0],
            [11.0, -8.0, -48.0],
            [-11.0, -8.0, -48.0],
            [-33.0, -8.0, -48.0],
            [-11.0, -8.0, -40.0],
            [11.0, -8.0, -38.0],
            [22.0, -8.0, -40.0],
            [33.0, -8.0, -42.0],
        ];
        let r_good: Vec<[f32; 3]> = (0..frames)
            .map(|f| {
                let p = l_good[(f + 4) % frames];
                [p[0], 8.0, p[2]]
            })
            .collect();
        let good_seq = IrAnimSequence {
            name: "RunF".into(),
            rate,
            num_frames: frames as i32,
            tracks: vec![
                crate::ir::IrBoneTrack {
                    bone: 1,
                    times: times.clone(),
                    translations: l_good,
                    rotations: vec![Q_IDENTITY; frames],
                    scales: Vec::new(),
                },
                crate::ir::IrBoneTrack {
                    bone: 2,
                    times: times.clone(),
                    translations: r_good,
                    rotations: vec![Q_IDENTITY; frames],
                    scales: Vec::new(),
                },
            ],
            notifies: vec![],
            curves: Vec::new(),
        };
        let good = check_foot_slide(&rig, &[good_seq], &rig, &[], &VerifyThresholds::default());
        assert_eq!(good.status, CheckStatus::Pass, "{good:?}");

        // Frozen feet (0 UU/s) must Fail.
        let frozen_seq = IrAnimSequence {
            name: "RunF".into(),
            rate,
            num_frames: frames as i32,
            tracks: vec![
                crate::ir::IrBoneTrack {
                    bone: 1,
                    times: times.clone(),
                    translations: vec![[0.0, -8.0, -48.0]; frames],
                    rotations: vec![Q_IDENTITY; frames],
                    scales: Vec::new(),
                },
                crate::ir::IrBoneTrack {
                    bone: 2,
                    times,
                    translations: vec![[0.0, 8.0, -48.0]; frames],
                    rotations: vec![Q_IDENTITY; frames],
                    scales: Vec::new(),
                },
            ],
            notifies: vec![],
            curves: Vec::new(),
        };
        let bad = check_foot_slide(&rig, &[frozen_seq], &rig, &[], &VerifyThresholds::default());
        assert_eq!(bad.status, CheckStatus::Fail, "{bad:?}");
    }

    #[test]
    fn planted_run_speed_measures_backward_x_despite_lateral_sway() {
        let mut mesh = IrSkeletalMesh::new("SwayTest");
        for (name, parent, t) in [
            ("Bip01", -1, [0.0, 0.0, 48.0]),
            ("Bip01 L Foot", 0, [0.0, -8.0, -48.0]),
            ("Bip01 R Foot", 0, [0.0, 8.0, -48.0]),
        ] {
            mesh.skeleton.bones.push(IrBone {
                name: name.into(),
                parent,
                bind_translation: t,
                bind_rotation: Q_IDENTITY,
                bind_scale: [1.0; 3],
            });
        }
        let rig = Rig::new(&mesh);
        let rate = 20.0f32;
        let frames = 8usize;
        let times: Vec<f32> = (0..frames).map(|f| f as f32 / rate).collect();
        // Left foot stays planted, travelling -22 UU/frame in X while
        // swaying sideways in Y; right foot is held higher up.
        let l: Vec<[f32; 3]> = (0..frames)
            .map(|f| {
                let y = -8.0 + if f % 2 == 0 { 4.0 } else { -4.0 };
                [33.0 - 22.0 * f as f32, y, -48.0]
            })
            .collect();
        let seq = IrAnimSequence {
            name: "RunF".into(),
            rate,
            num_frames: frames as i32,
            tracks: vec![
                crate::ir::IrBoneTrack {
                    bone: 1,
                    times: times.clone(),
                    translations: l,
                    rotations: vec![Q_IDENTITY; frames],
                    scales: Vec::new(),
                },
                crate::ir::IrBoneTrack {
                    bone: 2,
                    times,
                    translations: vec![[0.0, 8.0, -30.0]; frames],
                    rotations: vec![Q_IDENTITY; frames],
                    scales: Vec::new(),
                },
            ],
            notifies: vec![],
            curves: Vec::new(),
        };
        let (v, count) = measure_planted_run_speed(&rig, &seq).expect("speed");
        assert!(count > 0);
        assert!((v - 440.0).abs() < 1.0, "speed {v}");
    }

    #[test]
    fn non_biped_ut_righthand_reports_barrel_dot() {
        let mut stock = IrSkeletalMesh::new("StockRef");
        stock.skeleton.bones.push(IrBone {
            name: "Bip01 Pelvis".into(),
            parent: -1,
            bind_translation: [0.0, 0.0, 48.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        stock.skeleton.bones.push(IrBone {
            name: "Bip01 R Hand".into(),
            parent: 0,
            bind_translation: [15.0, 10.0, 5.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        stock.skeleton.bones.push(IrBone {
            name: "Bone_weapon".into(),
            parent: 1,
            bind_translation: [5.0, 0.0, 0.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        for z in [-44.0, 48.0] {
            stock.vertices.push(IrVertex {
                position: [0.0, 0.0, z],
                normal: [0.0, 0.0, 1.0],
                uv: [0.0, 0.0],
                influences: vec![IrInfluence {
                    bone: 0,
                    weight: 1.0,
                }],
            });
        }

        let mut subj = IrSkeletalMesh::new("NonBipedSubj");
        subj.skeleton.bones.push(IrBone {
            name: "pelvis".into(),
            parent: -1,
            bind_translation: [0.0, 0.0, 48.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        subj.skeleton.bones.push(IrBone {
            name: "spine_01".into(),
            parent: 0,
            bind_translation: [0.0, 0.0, 10.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        subj.skeleton.bones.push(IrBone {
            name: "hand_r".into(),
            parent: 1,
            bind_translation: [15.0, 10.0, -5.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        subj.skeleton.bones.push(IrBone {
            name: "ut_righthand".into(),
            parent: 2,
            bind_translation: [0.0, 0.0, 0.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        subj.vertices = stock.vertices.clone();

        let anims = vec![IrAnimSequence {
            name: "Idle_Rifle".into(),
            rate: 30.0,
            num_frames: 2,
            tracks: vec![],
            notifies: vec![],
            curves: Vec::new(),
        }];
        let s_rig = Rig::new(&subj);
        let r_rig = Rig::new(&stock);
        let rep = verify_character_against_stock(
            "NonBipedSubj",
            &s_rig,
            &anims,
            "StockRef",
            &r_rig,
            &anims,
            &VerifyThresholds::default(),
        );
        let weap = rep.checks.iter().find(|c| c.name == "weapons").unwrap();
        assert_eq!(weap.status, CheckStatus::Pass, "{weap:?}");
        let dot = weap.details["barrel_dot"]
            .as_f64()
            .expect("expected barrel_dot on ut_righthand");
        assert!((dot - 1.0).abs() < 1e-4, "dot={dot}");

        let (s, c) = 42.5_f32.to_radians().sin_cos();
        // X roll tips the barrel. Z twist keeps the barrel aligned but rolls the gun.
        for (rotation, expected_dot) in [
            ([s, 0., 0., c], 85_f64.to_radians().cos()),
            ([0., 0., s, c], 1.),
        ] {
            subj.skeleton.bones[3].bind_rotation = rotation;
            let result = check_weapon_grip(
                &Rig::new(&subj),
                &anims,
                92.,
                &r_rig,
                &anims,
                92.,
                &VerifyThresholds::default(),
            );
            assert_eq!(result.status, CheckStatus::Fail, "{result:?}");
            assert!((result.details["barrel_dot"].as_f64().unwrap() - expected_dot).abs() < 1e-4);
            assert!((result.details["weapon_rotation_deg"].as_f64().unwrap() - 85.).abs() < 1e-3);
        }
    }
}
