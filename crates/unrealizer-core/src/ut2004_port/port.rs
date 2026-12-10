// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Shared UT2004 mathematical calibration and staging pipeline (`port-ut2004`).
//!
//! Takes any normalized [`PortSourceBundle`] (from UC1, UC2, and in later
//! phases Unreal II, UT3, UT99), applies the exact UT2004 math solvers against
//! live stock UT2004 baselines, emits ready-to-compile UT2004 package files
//! (`.psk`, `.psa`, `.tga`, `.uc`, `.upl`), and returns a complete mathematical
//! proof report.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::error::Result;
use crate::games::sanitize_name;
use crate::games::ut2004::{character_files, stock_content};

use super::adapters::{AttachTag, PortSourceBundle, SourceGame};
use super::calibrate::{
    apply_leaf_bone_basis_pre_mult, default_loop_sequences, enforce_quat_continuity_and_seams,
    floor_grounded_sequence, solve_scale_and_floor, solve_weapon_and_akimbo_basis, QuatAuditReport,
    ScaleFloorSolution, WeaponBasisSolution,
};
use super::pose::{bounds, floor_z, Rig};
use super::upl::{audit_upl, parse_upl, UplAudit};
use super::verify::{
    pick_stock_archetype, same_rig_family, verify_character_against_stock, PortVerifyReport,
    VerifyThresholds,
};

#[derive(Debug, Clone)]
pub struct PortOptions {
    /// Target character / package name (sanitized to valid UE2 identifier).
    pub name: String,
    /// Optional UT2004 install root for live stock baseline measurement and
    /// stock `.upl` name-collision checks.
    pub ut2004_root: Option<PathBuf>,
    /// Override target standing height in UU (default: measured from matched
    /// stock UT2004 archetype, or `91.5` UU when offline).
    pub target_height_override: Option<f32>,
    /// Override target idle floor Z in UU (default: measured from stock, or `-44.95`).
    pub target_floor_override: Option<f32>,
    /// Fix antipodal quaternion sign flips across all sequences (default `true`).
    pub fix_quat_continuity: bool,
    /// Anchor grounded movement/idle clips onto the UT2004 floor (default `true`).
    pub floor_grounded_clips: bool,
    /// Align `Bone_weapon` basis to stock reference on Biped-family rigs (default `true`).
    pub align_weapon_basis: bool,
}

impl PortOptions {
    pub fn new(name: impl Into<String>) -> Self {
        PortOptions {
            name: name.into(),
            ut2004_root: None,
            target_height_override: None,
            target_floor_override: None,
            fix_quat_continuity: true,
            floor_grounded_clips: true,
            align_weapon_basis: true,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PortCalibrationSummary {
    pub source_game: SourceGame,
    pub package_name: String,
    pub display_name: String,
    pub stock_baseline: Option<String>,
    pub scale_floor: ScaleFloorSolution,
    pub quat_audit: Option<QuatAuditReport>,
    pub grounded_clips_shifted: usize,
    pub max_clip_floor_shift_uu: f32,
    pub weapon_basis: Option<WeaponBasisSolution>,
    pub attach_tags: Vec<AttachTag>,
    pub upl_audit: UplAudit,
    pub notes: Vec<String>,
    pub verification: Option<PortVerifyReport>,
}

pub struct PortOutput {
    pub summary: PortCalibrationSummary,
    pub files: HashMap<PathBuf, Vec<u8>>,
}

const GROUNDED_CLIPS: &[&str] = &[
    "Idle_Rest",
    "Idle_Rifle",
    "Idle_Biggun",
    "Idle_Character01",
    "Idle_Character02",
    "Idle_Character03",
    "RunF",
    "RunB",
    "RunL",
    "RunR",
    "WalkF",
    "WalkB",
    "WalkL",
    "WalkR",
    "TurnL",
    "TurnR",
];

/// Run the full mathematical calibration, UT2004 file staging, and pre-compile
/// proof verification on a normalized [`PortSourceBundle`].
pub fn port_bundle_to_ut2004(
    mut bundle: PortSourceBundle,
    opts: &PortOptions,
) -> Result<PortOutput> {
    let package_name = sanitize_name(&opts.name);
    let mut notes = std::mem::take(&mut bundle.notes);

    // 1. Resolve live stock baseline when a UT2004 install is supplied.
    let stock_match = opts
        .ut2004_root
        .as_deref()
        .and_then(|root| pick_stock_archetype(root, &bundle.closure.character).ok());

    let (stock_label, target_h, target_floor) = if let Some((ref label, ref stock_ch)) = stock_match
    {
        let srig = Rig::new(&stock_ch.mesh);
        let sidle = stock_ch
            .animations
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case("Idle_Rifle"))
            .or_else(|| {
                stock_ch
                    .animations
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case("Idle_Rest"))
            });
        let spts = srig.skin_pawn(&srig.globals_at(sidle, 0.0), 1);
        let (_, shi) = bounds(&spts);
        let sfloor = floor_z(&spts);
        let sh = (shi[2] - sfloor).max(1.0);
        (
            Some(label.clone()),
            opts.target_height_override.unwrap_or(sh),
            opts.target_floor_override.unwrap_or(sfloor),
        )
    } else {
        (
            None,
            opts.target_height_override.unwrap_or(91.5),
            opts.target_floor_override.unwrap_or(-44.95),
        )
    };

    // 2. Enforce quaternion unit length & eliminate antipodal sign flips.
    let quat_audit = if opts.fix_quat_continuity && !bundle.closure.character.animations.is_empty()
    {
        let loops = default_loop_sequences();
        Some(enforce_quat_continuity_and_seams(
            &mut bundle.closure.character.animations,
            &loops,
            false,
        ))
    } else {
        None
    };

    // 3. Solve exact MESH SCALE and MESH ORIGIN for target standing height & floor.
    let idle_idx = bundle
        .closure
        .character
        .animations
        .iter()
        .position(|a| a.name.eq_ignore_ascii_case("Idle_Rifle"))
        .or_else(|| {
            bundle
                .closure
                .character
                .animations
                .iter()
                .position(|a| a.name.eq_ignore_ascii_case("Idle_Rest"))
        });
    let base_rot = bundle
        .closure
        .character
        .mesh
        .legacy_placement
        .map(|p| p.rotation)
        .unwrap_or([0, 0, 0]);
    let scale_floor = solve_scale_and_floor(
        &bundle.closure.character.mesh,
        idle_idx.and_then(|i| bundle.closure.character.animations.get(i)),
        target_h,
        target_floor,
        base_rot,
    )?;
    bundle.closure.character.mesh.legacy_placement = Some(scale_floor.placement());

    // 4. Anchor grounded locomotion/idle sequences so feet never float or sink.
    let mut grounded_clips_shifted = 0usize;
    let mut max_clip_floor_shift_uu = 0.0f32;
    if opts.floor_grounded_clips && !bundle.closure.character.animations.is_empty() {
        let mesh_snapshot = bundle.closure.character.mesh.clone();
        let cal_rig = Rig::new(&mesh_snapshot);
        for seq in &mut bundle.closure.character.animations {
            if GROUNDED_CLIPS
                .iter()
                .any(|g| seq.name.eq_ignore_ascii_case(g))
            {
                let shift = floor_grounded_sequence(&cal_rig, seq, target_floor);
                if shift.abs() > 1e-4 {
                    grounded_clips_shifted += 1;
                    max_clip_floor_shift_uu = max_clip_floor_shift_uu.max(shift.abs());
                }
            }
        }
    }

    // 5. Align Bone_weapon basis on Biped-family rigs against stock reference.
    let mut weapon_basis = None;
    if opts.align_weapon_basis {
        if let Some((_, ref stock_ch)) = stock_match {
            let subj_rig = Rig::new(&bundle.closure.character.mesh);
            let stock_rig = Rig::new(&stock_ch.mesh);
            if same_rig_family(&subj_rig, &stock_rig) {
                let s_idle = bundle
                    .closure
                    .character
                    .animations
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case("Idle_Rifle"));
                let r_idle = stock_ch
                    .animations
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case("Idle_Rifle"));
                if let Ok(sol) =
                    solve_weapon_and_akimbo_basis(&subj_rig, s_idle, &stock_rig, r_idle)
                {
                    if sol.barrel_dot_before < 0.9995 {
                        apply_leaf_bone_basis_pre_mult(
                            &mut bundle.closure.character.skeleton,
                            &mut bundle.closure.character.animations,
                            sol.weapon_bone_index,
                            sol.weapon_local_pre_mult,
                        );
                        bundle.closure.character.sync_mesh_skeleton();
                        notes.push(format!(
                            "calibrated {} basis: barrel dot {:.4} -> {:.4}",
                            sol.weapon_bone_name, sol.barrel_dot_before, sol.barrel_dot_after
                        ));
                    }
                    weapon_basis = Some(sol);
                }
            }
        }
    }

    // 6. Avoid DefaultName collisions against stock UT2004 UPL entries.
    let stock_names = opts
        .ut2004_root
        .as_deref()
        .map(load_stock_upl_names)
        .unwrap_or_default();
    let mut display_name = package_name.clone();
    if stock_names.contains(&display_name.to_ascii_lowercase()) {
        let suffix = match bundle.game {
            SourceGame::Uc1 => "_UC1",
            SourceGame::Uc2 => "_UC2",
            SourceGame::Ue2Generic => "_Port",
        };
        display_name = format!("{package_name}{suffix}");
        notes.push(format!(
            "suffixed DefaultName to \"{display_name}\" to avoid shadowing stock UT2004 roster"
        ));
    }

    // 7. Generate UT2004 package sources (.psk, .psa, .tga, .uc, .upl).
    let mut stock_info = opts
        .ut2004_root
        .as_deref()
        .map(|r| stock_content(r, stock_label.as_deref(), stock_label.as_deref()))
        .unwrap_or_default();
    if stock_info.portrait.is_none() {
        let is_fem = stock_label
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains("female"))
            || bundle
                .closure
                .character
                .skeleton
                .bones
                .iter()
                .any(|b| b.name.to_ascii_lowercase().starts_with("nf_b_"))
            || bundle
                .closure
                .character
                .name
                .to_ascii_lowercase()
                .contains("female");
        stock_info.portrait = Some(if is_fem {
            "PlayerPictures.cMercFemaleAA".into()
        } else {
            "PlayerPictures.cMercMaleAD".into()
        });
    }
    let mut files = character_files(&bundle.closure, &package_name, None, &stock_info)?;

    // Inject calibrated `#exec MESH ATTACHNAME` directives immediately after
    // `#exec MESH MODELIMPORT` (always before any future `defaultproperties`).
    if !bundle.attach_tags.is_empty() {
        let uc_path = PathBuf::from(format!("{package_name}/Classes/{package_name}.uc"));
        if let Some(uc_bytes) = files.get_mut(&uc_path) {
            let uc_text = String::from_utf8_lossy(uc_bytes).into_owned();
            let mesh_name = format!("{package_name}Mesh");
            let mut attach_block = String::new();
            for tag in &bundle.attach_tags {
                let _ = writeln!(
                    attach_block,
                    "#exec MESH ATTACHNAME MESH={mesh_name} BONE=\"{}\" TAG=\"{}\"",
                    tag.bone, tag.tag
                );
            }
            let updated = if let Some(pos) = uc_text.find("#exec MESH MODELIMPORT") {
                if let Some(eol) = uc_text[pos..].find('\n') {
                    let insert_at = pos + eol + 1;
                    format!(
                        "{}{}{}",
                        &uc_text[..insert_at],
                        attach_block,
                        &uc_text[insert_at..]
                    )
                } else {
                    format!("{uc_text}\n{attach_block}")
                }
            } else {
                format!("{uc_text}{attach_block}")
            };
            *uc_bytes = updated.into_bytes();
        }
    }

    // Update UPL DefaultName if suffixed, and audit the generated UPL.
    let upl_path = PathBuf::from(format!("System/{package_name}.upl"));
    if display_name != package_name {
        if let Some(upl_bytes) = files.get_mut(&upl_path) {
            let text = String::from_utf8_lossy(upl_bytes).replace(
                &format!("DefaultName=\"{package_name}\""),
                &format!("DefaultName=\"{display_name}\""),
            );
            *upl_bytes = text.into_bytes();
        }
    }
    let upl_recs = files
        .get(&upl_path)
        .map(|b| parse_upl(&String::from_utf8_lossy(b)))
        .unwrap_or_default();
    let upl_audit = audit_upl(&upl_recs, &stock_names);

    // 8. Run built-in mathematical proof verification on the calibrated character.
    let verification = stock_match.as_ref().map(|(label, stock_ch)| {
        let subj_rig = Rig::new(&bundle.closure.character.mesh);
        let stock_rig = Rig::new(&stock_ch.mesh);
        verify_character_against_stock(
            &display_name,
            &subj_rig,
            &bundle.closure.character.animations,
            label,
            &stock_rig,
            &stock_ch.animations,
            &VerifyThresholds::default(),
        )
    });

    let summary = PortCalibrationSummary {
        source_game: bundle.game,
        package_name,
        display_name,
        stock_baseline: stock_label,
        scale_floor,
        quat_audit,
        grounded_clips_shifted,
        max_clip_floor_shift_uu,
        weapon_basis,
        attach_tags: bundle.attach_tags,
        upl_audit,
        notes,
        verification,
    };

    if let Ok(json_bytes) = serde_json::to_vec_pretty(&summary) {
        files.insert(PathBuf::from("port_report.json"), json_bytes);
    }

    Ok(PortOutput { summary, files })
}

fn load_stock_upl_names(ut2004_root: &Path) -> HashSet<String> {
    let mut names = HashSet::new();
    let sys = ut2004_root.join("System");
    for file in ["xplayersL1.upl", "xplayersL2.upl", "xaplayersl3.upl"] {
        let Ok(text) = std::fs::read_to_string(sys.join(file)) else {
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
