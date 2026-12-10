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
    /// Minimum barrel dot product vs stock for Biped-family weapon bones.
    pub weapon_barrel_warn_dot: f32,
    pub weapon_barrel_fail_dot: f32,
    /// Allowed vehicle seat joint delta as fraction of height (0.06 / 0.12).
    pub vehicle_warn_frac: f32,
    pub vehicle_fail_frac: f32,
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
            vehicle_warn_frac: 0.06,
            vehicle_fail_frac: 0.12,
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

/// Verify that every multi-material `SkeletalMesh` export in a compiled UE2
/// package has identity-routed `FMeshMaterial.TextureIndex` (`0..N-1`) rather
/// than `ucc make`'s zeroed-index bug.
pub fn verify_skeletal_mesh_materials(pkg_bytes: &[u8]) -> Result<MaterialRoutingAudit> {
    let pkg = Package::parse(pkg_bytes)?;
    let mut meshes_checked = 0usize;
    let mut broken_meshes = Vec::new();

    for export in &pkg.exports {
        if !export_class_name(&pkg, export).eq_ignore_ascii_case("SkeletalMesh") {
            continue;
        }
        meshes_checked += 1;
        let Ok((tex_count, mats)) = ue2::skeletal_mesh_material_offsets(&pkg, export, pkg_bytes)
        else {
            continue;
        };
        if mats.len() >= 2 && tex_count >= 2 && mats.iter().all(|&(_, _, idx)| idx == 0) {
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
    let mut stems = HashSet::new();
    for folder in ["System", "Animations", "Textures", "Sounds", "StaticMeshes"] {
        let dir = ut2004_root.join(folder);
        let Ok(entries) = std::fs::read_dir(&dir) else {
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
            ) {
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
    for slot in [
        "RunF", "RunB", "RunL", "RunR", "WalkF", "WalkB", "TurnL", "TurnR",
    ] {
        let Some(seq) = find_anim(subject_anims, slot) else {
            continue;
        };
        let frames = seq.num_frames.max(1) as usize;
        let step = (frames / 8).max(1);
        let mut min_z = f32::MAX;
        for f in (0..frames).step_by(step) {
            let pts = subject_rig.skin_pawn(&subject_rig.globals_at(Some(seq), f as f32), 2);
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

    PortVerifyReport::from_checks(subject_name.to_string(), stock_name.to_string(), checks)
}

const PELVIS_NAMES: &[&str] = &["Bip01 Pelvis", "b_Hips", "pelvis", "Bip01"];
const RHAND_NAMES: &[&str] = &["Bip01 R Hand", "b_RightHand", "rhand", "righthand"];
const LHAND_NAMES: &[&str] = &["Bip01 L Hand", "b_LeftHand", "lhand", "lefthand"];
const RKNEE_NAMES: &[&str] = &["Bip01 R Calf", "b_RightLeg", "rknee", "rcalf"];
const LKNEE_NAMES: &[&str] = &["Bip01 L Calf", "b_LeftLeg", "lknee", "lcalf"];
const RFOOT_NAMES: &[&str] = &["Bip01 R Foot", "b_RightAnkle", "rfoot"];
const LFOOT_NAMES: &[&str] = &["Bip01 L Foot", "b_LeftAnkle", "lfoot"];
const WEAPON_NAMES: &[&str] = &["Bone_weapon", "b_RightWeapon", "weapon"];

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
        subject_rig.bone_any(PELVIS_NAMES),
        stock_rig.bone_any(PELVIS_NAMES),
        subject_rig.bone_any(RHAND_NAMES),
        stock_rig.bone_any(RHAND_NAMES),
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

    let barrel_dot = match (
        subject_rig.bone_any(WEAPON_NAMES),
        stock_rig.bone_any(WEAPON_NAMES),
    ) {
        (Some(sw), Some(rw)) => {
            let sf = qrot(subject_rig.bone_rot_pawn(&sg, sw), [1.0, 0.0, 0.0]);
            let rf = qrot(stock_rig.bone_rot_pawn(&rg, rw), [1.0, 0.0, 0.0]);
            Some(dot(sf, rf).clamp(-1.0, 1.0))
        }
        _ => None,
    };

    let mut status = if rhand_frac > thresholds.weapon_hand_fail_frac {
        CheckStatus::Fail
    } else if rhand_frac > thresholds.weapon_hand_warn_frac {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    };
    if let Some(bd) = barrel_dot {
        if bd < thresholds.weapon_barrel_fail_dot {
            status = status.worst(CheckStatus::Fail);
        } else if bd < thresholds.weapon_barrel_warn_dot {
            status = status.worst(CheckStatus::Warn);
        }
    }

    let barrel_txt = match barrel_dot {
        Some(d) => format!(", barrel dot {d:.3}"),
        None => String::new(),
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
            "barrel_dot": barrel_dot,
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
        subject_rig.bone_any(PELVIS_NAMES),
        stock_rig.bone_any(PELVIS_NAMES),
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

    let pairs: &[(&str, &[&str])] = &[
        ("rhand", RHAND_NAMES),
        ("lhand", LHAND_NAMES),
        ("rknee", RKNEE_NAMES),
        ("lknee", LKNEE_NAMES),
        ("rfoot", RFOOT_NAMES),
        ("lfoot", LFOOT_NAMES),
    ];

    let mut worst_frac = 0.0f32;
    let mut worst_joint = String::new();
    let mut per_joint = serde_json::Map::new();
    for &(label, names) in pairs {
        if let (Some(sb), Some(rb)) = (subject_rig.bone_any(names), stock_rig.bone_any(names)) {
            let s_rel =
                super::pose::scale(sub(subject_rig.bone_pawn(&sg, sb), s_pelv), 1.0 / subj_h);
            let r_rel =
                super::pose::scale(sub(stock_rig.bone_pawn(&rg, rb), r_pelv), 1.0 / stock_h);
            let d = len(sub(s_rel, r_rel));
            per_joint.insert(label.into(), serde_json::json!(d));
            if d > worst_frac {
                worst_frac = d;
                worst_joint = label.to_string();
            }
        }
    }

    let status = if per_joint.is_empty() {
        CheckStatus::Skip
    } else if worst_frac > thresholds.vehicle_fail_frac {
        CheckStatus::Fail
    } else if worst_frac > thresholds.vehicle_warn_frac {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    };

    CheckItem {
        name: "vehicles".into(),
        status,
        summary: format!(
            "Vehicle_Driving max joint delta {:.1}% of height ({worst_joint})",
            worst_frac * 100.0
        ),
        details: serde_json::json!({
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

    let status = if !missing_core.is_empty() {
        CheckStatus::Fail
    } else if quat.flips_found > 0 {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    };

    CheckItem {
        name: "animations".into(),
        status,
        summary: format!(
            "{} sequences, {} missing core slots, {} quat sign flips, max loop seam {:.1} deg",
            anims.len(),
            missing_core.len(),
            quat.flips_found,
            quat.max_seam_deg
        ),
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

/// High-level package verifier: loads a built UT2004 character `.ukx`/`.u`,
/// resolves its embedded or external `MeshAnimation`, loads stock UT2004
/// `HumanMaleA.MercMaleD` as live baseline, and runs all geometric, binary
/// `FMeshMaterial`, and static retail 3369 import checks.
pub fn verify_package_against_install(
    pkg_path: &Path,
    mesh_name: Option<&str>,
    anim_override: Option<&str>,
    ut2004_root: &Path,
    extra_search_dirs: &[PathBuf],
) -> Result<PortVerifyReport> {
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

    // Load stock baseline: HumanMaleA.MercMaleD from UT2004 install.
    let stock_path = ut2004_root.join("Animations").join("HumanMaleA.ukx");
    let stock_bytes = std::fs::read(&stock_path).map_err(|e| {
        ParseError::Unsupported(format!(
            "cannot read stock UT2004 baseline {}: {e}",
            stock_path.display()
        ))
    })?;
    let stock_pkg = Package::parse(&stock_bytes)?;
    let stock_char = ue2::read_character_named(&stock_pkg, &stock_bytes, Some("MercMaleD"))?;

    let subj_rig = Rig::new(&character.mesh);
    let stock_rig = Rig::new(&stock_char.mesh);
    let mut report = verify_character_against_stock(
        &character.name,
        &subj_rig,
        &character.animations,
        "HumanMaleA.MercMaleD",
        &stock_rig,
        &stock_char.animations,
        &VerifyThresholds::default(),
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
                "{} mesh(es) have zeroed FMeshMaterial.TextureIndex (run patch_compiled_skeletal_mesh_material_indices)",
                mat_audit.broken_meshes.len()
            )
        },
        details: serde_json::to_value(&mat_audit).unwrap_or_default(),
    });

    // Retail 3369 static import check.
    let stock_stems = discover_install_packages(ut2004_root);
    let mut pack_stems = HashSet::new();
    for dir in &search_dirs {
        if dir.starts_with(ut2004_root) {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                if let Some(stem) = e.path().file_stem().and_then(|s| s.to_str()) {
                    pack_stems.insert(stem.to_ascii_lowercase());
                }
            }
        }
    }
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
}
