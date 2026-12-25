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
use crate::games::ut2004::{
    character_files_with_team, slot_texture_names, stock_content, SlotTeamSkins,
};

use super::adapters::{AttachTag, PortSourceBundle, SourceGame};
use super::calibrate::{
    apply_leaf_bone_basis_pre_mult, default_loop_sequences, enforce_quat_continuity_and_seams,
    floor_grounded_sequence, solve_facing_yaw_from_gait, solve_facing_yaw_snap,
    solve_scale_and_floor, solve_weapon_and_akimbo_basis, upsample_coarse_loops, QuatAuditReport,
    ScaleFloorSolution, WeaponBasisSolution,
};
use super::motion::{
    add_stock_sockets, align_vehicle_seat, align_weapon_hold, body_sockets,
    detect_footstep_notifies, is_standing_slot, match_locomotion_gait_rate,
    match_stock_floor_track, planted_foot_speed, retarget_stock_clip, retarget_stock_clip_delta,
    retarget_stock_limbs_delta, retime_sequence, seat_pelvis_height, shared_bones,
    shoulder_yaw_deg, smooth_upper_body_sequence, straighten_trunk, synthesize_hit_flinch,
    synthesize_vehicle_driving, turn_whole_clip, twist_trunk_back, unfit_for_stock_slot,
};
use super::pose::{bounds, floor_z, len, sub, Rig};
use super::team::{resolve_team_skin, TeamSkinReport, TextureSearch};
use super::upl::{audit_upl, parse_upl, UplAudit};
use super::verify::{
    find_joint, guess_female, measure_planted_run_speed, pick_stock_archetype, same_rig_family,
    verify_character_against_stock, CheckStatus, PortVerifyReport, VerifyThresholds,
};

#[derive(Debug, Clone)]
pub struct PortOptions {
    /// Target character / package name (sanitized to valid UE2 identifier).
    pub name: String,
    /// Optional movement/combat donor for the Golem bake.
    pub golem_donor_agent: Option<PathBuf>,
    /// Stage U2AnimRuntime with a rules subclass for the exported mesh.
    pub golem_rules_uc: bool,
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
    /// Synthesize a two-bone IK seated `Vehicle_Driving` clip from stock UT2004
    /// when missing or far off stock seats (default `true`).
    pub synthesize_vehicle_seat: bool,
    /// Detect real foot landings to populate UT2004 `PlayFootStepLeft`/`Right`
    /// notifies on locomotion loops (default `true`).
    pub detect_footsteps: bool,
    /// Match locomotion clip playback rates to UT2004 pawn speeds (`440`/`176` UU/s)
    /// to reduce foot slide (default `true`).
    pub match_gait_rate: bool,
    /// Move both hands of weapon-stance clips onto the stock UT2004 grip when the
    /// `weapons` check fails (default `true`).
    pub align_weapon_hold: bool,
    /// Apply zero-phase upper-body mocap smoothing (automatically enabled for
    /// Unreal II Golem rigs; default `false` for clean hand-keyed rigs).
    pub smooth_upper_body: bool,
    /// Keep every source clip in its UT2004 slot (sped up to UT2004's pace)
    /// instead of giving unfit ones way to stock's. Always on for Unreal II.
    pub keep_source_clips: bool,
    /// Move the lowest point of idle, walk, run and turn clips onto stock's
    /// footing frame by frame. `None` = per game: off for UT99 (its own
    /// footing is kept as the original plays it), on for every other game.
    pub stock_footing: Option<bool>,
    /// Packages searched for team skins (red, blue, green, gold): the source,
    /// its skin and sibling packages, and UT2004 `PlayerSkins.utx`.
    pub team_search_paths: Vec<PathBuf>,
    /// The port's own voice and effort sounds (default: the species' stock ones).
    pub voice: Option<super::voice::VoiceSpec>,
}

impl PortOptions {
    pub fn new(name: impl Into<String>) -> Self {
        PortOptions {
            name: name.into(),
            golem_donor_agent: None,
            golem_rules_uc: false,
            ut2004_root: None,
            target_height_override: None,
            target_floor_override: None,
            fix_quat_continuity: true,
            floor_grounded_clips: true,
            align_weapon_basis: true,
            synthesize_vehicle_seat: true,
            detect_footsteps: true,
            match_gait_rate: true,
            align_weapon_hold: true,
            smooth_upper_body: false,
            keep_source_clips: false,
            stock_footing: None,
            team_search_paths: Vec::new(),
            voice: None,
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
    /// Team skins written for skins 0 and 1, and how each was made.
    pub team_skins: Vec<TeamSkinReport>,
}

pub struct PortOutput {
    pub summary: PortCalibrationSummary,
    pub files: HashMap<PathBuf, Vec<u8>>,
    /// The final calibrated character the files were written from (for the
    /// compiled read-back check).
    pub character: crate::ir::IrCharacter,
}

/// Upper-body weapon-stance clips re-gripped by `align_weapon_hold`.
const WEAPON_HOLD_CLIPS: &[&str] = &[
    "Idle_Rifle",
    "Idle_Biggun",
    "Rifle_Aimed",
    "Biggun_Aimed",
    "Rifle_Burst",
    "Biggun_Burst",
    "Crouch_Aimed",
    "Crouch_Burst",
];

/// Stock UT2004 core slots filled from the character's own similar clips when
/// the source has no exact match: `(slot, hold_first_frame, candidates)`.
/// First candidate present (case-insensitive) wins.
const CORE_SLOT_FILLS: &[(&str, bool, &[&str])] = &[
    ("TurnL", false, &["TurnLg", "TurnSm", "Turn", "WalkL"]),
    ("TurnR", false, &["TurnLg", "TurnSm", "Turn", "WalkR"]),
    ("Rifle_Aimed", true, &["Aim_Straight_Rif", "Idle_Rifle"]),
    (
        "Rifle_Burst",
        false,
        &["Fire_Rif", "Rifle_Aimed", "Idle_Rifle"],
    ),
    ("Biggun_Aimed", true, &["Rifle_Aimed", "Idle_Biggun"]),
    ("Biggun_Burst", false, &["Rifle_Burst", "Idle_Biggun"]),
    (
        "Crouch_Aimed",
        true,
        &["crouch_idle_ready_rif", "Duck", "Crouch"],
    ),
    ("Crouch_Burst", true, &["Crouch_Aimed"]),
    ("WallDodgeF", false, &["DodgeF"]),
    ("WallDodgeB", false, &["DodgeB"]),
    ("WallDodgeL", false, &["DodgeL"]),
    ("WallDodgeR", false, &["DodgeR"]),
    (
        "DoubleJumpF",
        false,
        &["Dbl_Jump_Fwd_Up_Rif", "Flip", "DodgeF"],
    ),
    ("DoubleJumpB", false, &["Dbl_Jump_Bwd_Up_Rif", "DodgeB"]),
    ("DoubleJumpL", false, &["Dbl_Jump_Lt_Up_Rif", "DodgeL"]),
    ("DoubleJumpR", false, &["Dbl_Jump_Rt_Up_Rif", "DodgeR"]),
    ("Weapon_Switch", false, &["Cockgun", "CockgunL"]),
    ("HitF", false, &["GutHit", "Hitreaction"]),
    ("HitB", false, &["HeadHit", "Hit_Head", "Hitreaction"]),
    ("HitL", false, &["LeftHit", "Hitreaction"]),
    ("HitR", false, &["RightHit", "Hitreaction"]),
    ("DeathR", false, &["DeathL", "DeathF", "DeathB"]),
    ("DeathL", false, &["DeathR", "DeathF", "DeathB"]),
    ("DeathF", false, &["DeathB", "DeathL", "DeathR"]),
    ("DeathB", false, &["DeathF", "DeathL", "DeathR"]),
    ("Specific_1", false, &["Gesture_Taunt01", "Idle_Rest"]),
    (
        "PThrust",
        false,
        &["Gesture_Taunt02", "Gesture_Taunt01", "Idle_Rest"],
    ),
    (
        "AssSmack",
        false,
        &["Gesture_Taunt03", "Gesture_Taunt01", "Idle_Rest"],
    ),
    ("ThroatCut", false, &["Gesture_Taunt01", "Idle_Rest"]),
];

/// Last-resort fills, applied only after every stock clip that could be
/// retargeted has been (`fill_core_slots(.., true)`). Bot-class stock
/// references (`Bot.BotA`) carry only the first taunt and idle-character clip,
/// so a port matched to one has nothing to retarget for the rest; cross-fill
/// them from the first / the rest idle.
const FINAL_SLOT_FILLS: &[(&str, bool, &[&str])] = &[
    ("Gesture_Taunt02", false, &["Gesture_Taunt01", "Idle_Rest"]),
    (
        "Gesture_Taunt03",
        false,
        &["Gesture_Taunt02", "Gesture_Taunt01", "Idle_Rest"],
    ),
    (
        "Idle_Character02",
        false,
        &["Idle_Character01", "Idle_Rest"],
    ),
    (
        "Idle_Character03",
        false,
        &["Idle_Character02", "Idle_Character01", "Idle_Rest"],
    ),
];

/// Stock UT2004 slots a port must have. Any still missing after the
/// character's own clips and stand-ins (`CORE_SLOT_FILLS`) gets stock's clip
/// retargeted onto its skeleton, pose for pose (UC2 has no swimming; U2XMP
/// rigs have no `Jump_Land`; U2 story rigs and Skaarj miss some loops). The
/// later steps (weapon hold, footing, timing) then treat it like any clip.
const STOCK_RETARGET_SLOTS: &[&str] = &[
    "Idle_Rest",
    "Idle_Rifle",
    "Idle_Biggun",
    "RunF",
    "RunB",
    "RunL",
    "RunR",
    "WalkF",
    "WalkB",
    "WalkL",
    "WalkR",
    "Crouch",
    "CrouchF",
    "CrouchB",
    "CrouchL",
    "CrouchR",
    "TurnL",
    "TurnR",
    "Crouch_TurnL",
    "Crouch_TurnR",
    "Jump_Takeoff",
    "Jump_Mid",
    "Jump_Land",
    "DodgeF",
    "DodgeB",
    "DodgeL",
    "DodgeR",
    "DoubleJumpF",
    "DoubleJumpB",
    "DoubleJumpL",
    "DoubleJumpR",
    "WallDodgeF",
    "WallDodgeB",
    "WallDodgeL",
    "WallDodgeR",
    "Weapon_Switch",
    "SwimF",
    "SwimB",
    "SwimL",
    "SwimR",
    "Swim_Tread",
];

/// Fill missing stock UT2004 core slots from the character's own clips
/// (`CORE_SLOT_FILLS`), then synthesize hit flinches for rigs that still have
/// none. Returns the names of the slots added.
fn fill_core_slots(character: &mut crate::ir::IrCharacter, final_pass: bool) -> Vec<String> {
    let mut added = Vec::new();
    let finals: &[(&str, bool, &[&str])] = if final_pass { FINAL_SLOT_FILLS } else { &[] };
    for &(slot, hold, cands) in CORE_SLOT_FILLS.iter().chain(finals) {
        let anims = &character.animations;
        if anims.iter().any(|a| a.name.eq_ignore_ascii_case(slot)) {
            continue;
        }
        let Some(src) = cands
            .iter()
            .find_map(|c| anims.iter().find(|a| a.name.eq_ignore_ascii_case(c)))
        else {
            continue;
        };
        let mut seq = src.clone();
        seq.name = slot.to_string();
        if hold {
            let rig = Rig::new(&character.mesh);
            let locals = rig.locals_at(src, 0.0);
            seq.num_frames = 1;
            seq.notifies.clear();
            seq.tracks = locals
                .iter()
                .enumerate()
                .map(|(b, l)| crate::ir::IrBoneTrack {
                    bone: b,
                    times: vec![0.0],
                    rotations: vec![l.0],
                    translations: vec![l.1],
                    scales: Vec::new(),
                })
                .collect();
        }
        character.animations.push(seq);
        added.push(slot.to_string());
    }
    let base = character
        .animations
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("Idle_Rifle"))
        .cloned();
    if let Some(base) = base {
        for (slot, dir) in [
            ("HitF", [-1.0, 0.0, 0.0]),
            ("HitB", [1.0, 0.0, 0.0]),
            ("HitL", [0.0, 1.0, 0.0]),
            ("HitR", [0.0, -1.0, 0.0]),
        ] {
            if character
                .animations
                .iter()
                .any(|a| a.name.eq_ignore_ascii_case(slot))
            {
                continue;
            }
            let rig = Rig::new(&character.mesh);
            if let Some(seq) = synthesize_hit_flinch(&rig, &base, slot, dir) {
                character.animations.push(seq);
                added.push(format!("{slot} (synthesized flinch)"));
            }
        }
    }
    added
}

/// Locomotion loops the engine moves at fixed pawn speeds: matched to stock by
/// planted-foot speed so feet don't slide.
const STOCK_SPEED_LOOPS: &[&str] = &[
    "RunF", "RunB", "RunL", "RunR", "WalkF", "WalkB", "WalkL", "WalkR", "CrouchF", "CrouchB",
    "CrouchL", "CrouchR",
];

/// One-shots whose length is tied to gameplay timing: matched to stock length.
const STOCK_LENGTH_CLIPS: &[&str] = &[
    "Weapon_Switch",
    "Rifle_Burst",
    "Biggun_Burst",
    "Crouch_Burst",
    "Jump_Takeoff",
    "Jump_Land",
    "DodgeF",
    "DodgeB",
    "DodgeL",
    "DodgeR",
    "DoubleJumpF",
    "DoubleJumpB",
    "DoubleJumpL",
    "DoubleJumpR",
    "WallDodgeF",
    "WallDodgeB",
    "WallDodgeL",
    "WallDodgeR",
    "TurnL",
    "TurnR",
    "HitF",
    "HitB",
    "HitL",
    "HitR",
    "Hit_Head",
];

/// Clips whose lowest point follows stock's frame by frame (step 5e2): the
/// standing, walking, running, crouching and turning loops.
const STOCK_FOOTING_CLIPS: &[&str] = &[
    "Idle_Rest",
    "Idle_Rifle",
    "Idle_Biggun",
    "RunF",
    "RunB",
    "RunL",
    "RunR",
    "WalkF",
    "WalkB",
    "WalkL",
    "WalkR",
    "Crouch",
    "CrouchF",
    "CrouchB",
    "CrouchL",
    "CrouchR",
    "TurnL",
    "TurnR",
];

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
pub fn port_bundle_to_ut2004(bundle: PortSourceBundle, opts: &PortOptions) -> Result<PortOutput> {
    stage(bundle, None, opts)
}

pub(super) fn filter_notifies(seq: &mut crate::ir::IrAnimSequence) {
    seq.notifies.retain(|n| {
        !n.function.is_empty()
            && !n.function.eq_ignore_ascii_case("None")
            && !n.function.contains(char::is_whitespace)
    });
}

/// Leave room for the longest generated class suffix, SoundGroup.
pub fn check_port_name(name: &str) -> Result<()> {
    if name.len() > 53 {
        return Err(crate::ParseError::InvalidData {
            offset: 0,
            message: format!("UT2004 package name {name} exceeds 53 characters"),
        });
    }
    Ok(())
}

fn add_footsteps(rig: &Rig<'_>, seq: &mut crate::ir::IrAnimSequence) -> usize {
    if seq
        .notifies
        .iter()
        .any(|n| n.function.to_ascii_lowercase().contains("step"))
    {
        return 0;
    }
    let steps = detect_footstep_notifies(rig, seq);
    let count = steps.len();
    if count > 0 {
        seq.notifies.extend(steps);
        seq.notifies.sort_by(|a, b| a.time.total_cmp(&b.time));
    }
    count
}

/// Refuses, before anything is written, to replace a file in a package folder
/// that is not ours: a script someone wrote by hand, a model or a texture.
pub fn check_staged_classes(root: &Path, files: &HashMap<PathBuf, Vec<u8>>) -> std::io::Result<()> {
    let ours = |pkg: &str| {
        std::fs::read(root.join(format!("{pkg}/Classes/{pkg}.uc")))
            .is_ok_and(|b| b.starts_with(b"// Generated by Unrealizer."))
    };
    // Always name the same file when several are in the way.
    let files = staged_order(files);
    for (upl, _) in files.iter().filter(|(p, _)| p.starts_with("System")) {
        let is_upl = upl.extension().is_some_and(|e| e == "upl");
        let Some(pkg) = upl.file_stem().and_then(|s| s.to_str()).filter(|_| is_upl) else {
            continue;
        };
        if ours(pkg) {
            continue;
        }
        for (rel, bytes) in files.iter().filter(|(rel, _)| rel.starts_with(pkg)) {
            let dest = root.join(rel);
            let script = rel
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("uc"));
            if !script && dest.try_exists()? && std::fs::read(&dest)? != **bytes {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!(
                        "refusing to overwrite {}: Unrealizer did not make the package {pkg}",
                        dest.display()
                    ),
                ));
            }
        }
    }
    for (rel, bytes) in files {
        if !rel
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("uc"))
        {
            continue;
        }
        let Some(dir) = rel.parent().filter(|d| d.ends_with("Classes")) else {
            continue;
        };
        let Some(pkg) = dir
            .parent()
            .and_then(Path::file_name)
            .and_then(|p| p.to_str())
        else {
            continue;
        };
        // Our shared runtime has no marker and is rewritten by every Golem port.
        if pkg.eq_ignore_ascii_case("U2AnimRuntime") {
            continue;
        }
        let dest = root.join(rel);
        if !dest.try_exists()? {
            continue;
        }
        let old = std::fs::read(&dest)?;
        // Older generated packages had unmarked species stubs.
        if old != *bytes && !old.starts_with(b"// Generated by Unrealizer") && !ours(pkg) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("refusing to overwrite handwritten class {}", dest.display()),
            ));
        }
    }
    Ok(())
}

/// The files in the order to write them: each package's own class comes first,
/// so a run that breaks off halfway still counts as ours next time.
pub fn staged_order(files: &HashMap<PathBuf, Vec<u8>>) -> Vec<(&PathBuf, &Vec<u8>)> {
    let mut sorted: Vec<_> = files.iter().collect();
    sorted.sort_by_key(|(rel, _)| {
        let pkg = rel.iter().next();
        let own_class =
            pkg.is_some() && rel.file_stem() == pkg && rel.extension().is_some_and(|e| e == "uc");
        (!own_class, *rel)
    });
    sorted
}

/// After a rebuild without a voice, removes the voice files an earlier run
/// generated. `root` must be canonical.
pub fn remove_old_voice(root: &Path, files: &HashMap<PathBuf, Vec<u8>>) -> std::io::Result<()> {
    for upl in files
        .keys()
        .filter(|p| p.starts_with("System") && p.extension().is_some_and(|e| e == "upl"))
    {
        let Some(pkg) = upl.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let int = PathBuf::from(format!("System/{pkg}.int"));
        if files.contains_key(&int) {
            continue;
        }
        for rel in [
            PathBuf::from(format!("{pkg}/Classes/{pkg}Voice.uc")),
            PathBuf::from(format!("{pkg}/Classes/{pkg}SoundGroup.uc")),
            int,
        ] {
            let path = root.join(&rel);
            if files.contains_key(&rel)
                || path.is_symlink()
                || !path.is_file()
                || !path.canonicalize()?.starts_with(root)
            {
                continue;
            }
            let bytes = std::fs::read(&path)?;
            let Ok(text) = std::str::from_utf8(&bytes) else {
                continue;
            };
            let ours = if rel.extension().is_some_and(|e| e == "int") {
                text.lines().count() == 2 && text.lines().next() == Some("[Public]")
                    && text.lines().nth(1)
                        .and_then(|line| line.strip_prefix(&format!("Object=(Name={pkg}.{pkg}Voice,Class=Class,MetaClass=XGame.xVoicePack,Description=\"")))
                        .and_then(|s| s.strip_suffix("\")"))
                        .is_some_and(|description| !description.contains('"'))
            } else {
                text.starts_with("// Generated by Unrealizer port-ut2004 from a voice spec.")
            };
            if ours {
                std::fs::remove_file(path)?;
            }
        }
    }
    Ok(())
}

/// The bytes to write for a staged `KarmaData/<Pkg>.ka` when a pack of that
/// name exists: it keeps its other ragdolls.
pub fn merge_staged_pack(
    root: &Path,
    rel: &Path,
    bytes: &[u8],
) -> std::io::Result<Option<Vec<u8>>> {
    let dest = root.join(rel);
    let name = rel.file_stem().and_then(|s| s.to_str());
    let is_pack = rel.starts_with("KarmaData") && rel.extension().is_some_and(|e| e == "ka");
    let Some(name) = name.filter(|_| is_pack) else {
        return Ok(None);
    };
    if !dest.try_exists()? {
        return Ok(None);
    }
    let doc = super::ka::parse(&String::from_utf8_lossy(bytes));
    let asset = super::ka::find_asset(&doc, name).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "missing staged ragdoll")
    })?;
    Ok(Some(super::ka::merge_pack(&dest, asset)?.into_bytes()))
}

pub(super) fn stage(
    mut bundle: PortSourceBundle,
    mut bake: Option<&mut super::golem_bake::BakeReport>,
    opts: &PortOptions,
) -> Result<PortOutput> {
    let package_name = sanitize_name(&opts.name);
    check_port_name(&package_name)?;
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

    // When linking a stock UT2004 MeshAnimation directly via `#exec MESH DEFAULTANIM`
    // (e.g. UT99 vertex meshes auto-rigged onto a stock UT2004 Biped), the stock
    // animation package is immutable on disk — skip mutating animations in memory
    // so pre-compile verification reflects the true in-game stock animations.
    // Baked Golem clips are also final. Only package placement and missing
    // stock slots may change, never the source motion or attachment bones.
    let calibrate_motion = bundle.stock_anim_link.is_none() && bake.is_none();

    // 2. Enforce quaternion unit length & eliminate antipodal sign flips.
    let quat_audit = if calibrate_motion
        && opts.fix_quat_continuity
        && !bundle.closure.character.animations.is_empty()
    {
        let loops = default_loop_sequences();
        let audit = enforce_quat_continuity_and_seams(
            &mut bundle.closure.character.animations,
            &loops,
            false,
        );
        let upsampled = upsample_coarse_loops(&mut bundle.closure.character.animations, &loops, 12);
        if upsampled > 0 {
            notes.push(format!(
                "upsampled {upsampled} coarse locomotion loop(s) (<= 12 frames) 2x for smooth playback"
            ));
        }
        Some(audit)
    } else {
        None
    };

    // 2b. Auto-align horizontal facing yaw in 90-degree increments against the
    // stock UT2004 archetype so characters from any engine face +X forward.
    if calibrate_motion {
        if let Some((_, ref stock_ch)) = stock_match {
            let subj_rig = Rig::new(&bundle.closure.character.mesh);
            let stock_rig = Rig::new(&stock_ch.mesh);
            let s_idle = bundle
                .closure
                .character
                .animations
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("Idle_Rifle"))
                .or_else(|| {
                    bundle
                        .closure
                        .character
                        .animations
                        .iter()
                        .find(|a| a.name.eq_ignore_ascii_case("Idle_Rest"))
                });
            let st_idle = stock_ch
                .animations
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("Idle_Rifle"))
                .or_else(|| {
                    stock_ch
                        .animations
                        .iter()
                        .find(|a| a.name.eq_ignore_ascii_case("Idle_Rest"))
                });
            // The forward gait (`RunF`, or `WalkF` when a character has no native
            // run such as Tosc) says which way is forward when its feet are clear
            // about it; otherwise eye bones (when consistent with limb lines) or
            // limb lines say where the body faces.
            let gait_clip = bundle
                .closure
                .character
                .animations
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("RunF"))
                .or_else(|| {
                    bundle
                        .closure
                        .character
                        .animations
                        .iter()
                        .find(|a| a.name.eq_ignore_ascii_case("WalkF"))
                });
            let snap_yaw = solve_facing_yaw_snap(&subj_rig, s_idle, &stock_rig, st_idle);
            let yaw = gait_clip
                .and_then(|r| solve_facing_yaw_from_gait(&subj_rig, r))
                .or_else(|| {
                    crate::ut2004_port::calibrate::solve_facing_yaw_from_eyes(&subj_rig, s_idle)
                        .filter(|eye_yaw| {
                            (eye_yaw.unwrap_or(0) - snap_yaw.unwrap_or(0)).rem_euclid(65536)
                                != 32768
                        })
                })
                .unwrap_or(snap_yaw);
            if std::env::var_os("UNREALIZER_DEBUG_TURN").is_some() {
                let roles: Vec<String> = [
                    "pelvis", "head", "lelbow", "relbow", "lhand", "rhand", "lknee", "rknee",
                    "lfoot", "rfoot",
                ]
                .iter()
                .map(|r| {
                    format!(
                        "{r}={:?}",
                        crate::ut2004_port::verify::find_joint(&subj_rig, r).map(|i| subj_rig
                            .mesh
                            .skeleton
                            .bones[i]
                            .name
                            .clone())
                    )
                })
                .collect();
                eprintln!(
                    "facing {} gait={:?} snap={:?} hands={:?} eyes={:?} roles {}",
                    package_name,
                    gait_clip.and_then(|r| solve_facing_yaw_from_gait(&subj_rig, r)),
                    snap_yaw,
                    crate::ut2004_port::calibrate::solve_facing_yaw_from_hands(
                        &subj_rig, s_idle, &stock_rig, st_idle
                    ),
                    crate::ut2004_port::calibrate::solve_facing_yaw_from_eyes(&subj_rig, s_idle),
                    roles.join(" ")
                );
            }
            if let Some(yaw_delta) = yaw {
                let mut lp = bundle.closure.character.mesh.legacy_placement.unwrap_or(
                    crate::ir::mesh::LegacyMeshPlacement {
                        origin: [0.0; 3],
                        rotation: [0; 3],
                        scale: [1.0; 3],
                    },
                );
                let mut new_yaw = (lp.rotation[1] + yaw_delta).rem_euclid(65536);
                if new_yaw > 32768 {
                    new_yaw -= 65536;
                }
                lp.rotation[1] = new_yaw;
                bundle.closure.character.mesh.legacy_placement = Some(lp);
                notes.push(format!(
                    "auto-aligned horizontal facing yaw by {:+.0} deg to match UT2004 +X forward",
                    yaw_delta as f32 * 360.0 / 65536.0
                ));
            }
        }
    }

    // 2b. UT99 has its own death clips (`Dead1`..`Dead11`); UT2004 picks a
    // death by the side the pawn falls to (`DeathF/B/L/R`). Fill each slot
    // with the UT99 death whose fall points the same way as stock's.
    if matches!(bundle.game, SourceGame::Ut99) {
        if let Some((_, ref stock_ch)) = stock_match {
            let mapped = super::ut99::map_ut99_deaths(&mut bundle.closure.character, stock_ch);
            if !mapped.is_empty() {
                notes.push(format!(
                    "put UT99's own deaths in UT2004's death slots by fall direction: {}",
                    mapped.join(", ")
                ));
            }
        }
    }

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
    let mut scale_floor = solve_scale_and_floor(
        &bundle.closure.character.mesh,
        idle_idx.and_then(|i| bundle.closure.character.animations.get(i)),
        target_h,
        target_floor,
        base_rot,
    )?;
    bundle.closure.character.mesh.legacy_placement = Some(scale_floor.placement());

    if let Some(report) = &mut bake {
        if let Some((_, stock)) = &stock_match {
            report.match_mesh_scale(&mut bundle.closure.character, stock, &mut scale_floor);
            report.fill_missing(&mut bundle.closure.character, stock)?;
        } else {
            notes.push("No UT2004 baseline available for missing Golem slots".into());
        }
    }

    // A UT99 character keeps the footing of its own clips.
    let stock_footing = opts
        .stock_footing
        .unwrap_or(!matches!(bundle.game, SourceGame::Ut99));

    // 4. Floor grounded locomotion/idle sequences so feet never float or sink.
    // Crouch clips are done here only where step 5e2 does not match stock's floor.
    let mut grounded_clips_shifted = 0usize;
    let mut max_clip_floor_shift_uu = 0.0f32;
    if calibrate_motion
        && opts.floor_grounded_clips
        && !bundle.closure.character.animations.is_empty()
    {
        let mesh_snapshot = bundle.closure.character.mesh.clone();
        let cal_rig = Rig::new(&mesh_snapshot);
        for seq in &mut bundle.closure.character.animations {
            let listed = |l: &[&str]| l.iter().any(|g| seq.name.eq_ignore_ascii_case(g));
            if listed(GROUNDED_CLIPS) || !stock_footing && listed(STOCK_FOOTING_CLIPS) {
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
    if calibrate_motion && opts.align_weapon_basis {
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

    // 5b. Smooth noisy upper-body mocap tracks (enabled automatically for
    // Unreal II Golem sets or explicitly via `opts.smooth_upper_body`).
    if calibrate_motion
        // Not automatic for Unreal II any more: the Blender audit showed the
        // smoothing softened every Unreal II clip (arms up to 37 degrees off
        // the original); without it all clips match Unreal II exactly.
        && opts.smooth_upper_body
        && !bundle.closure.character.animations.is_empty()
    {
        let mesh_snap = bundle.closure.character.mesh.clone();
        let cal_rig = Rig::new(&mesh_snap);
        let loops = default_loop_sequences();
        let mut tracks_smoothed = 0usize;
        for seq in &mut bundle.closure.character.animations {
            let is_loop = loops.contains(&seq.name.to_ascii_lowercase());
            tracks_smoothed += smooth_upper_body_sequence(&cal_rig, seq, 1.0, is_loop);
        }
        if tracks_smoothed > 0 {
            notes.push(format!(
                "applied zero-phase upper-body smoothing across {tracks_smoothed} track(s) (legs preserved)"
            ));
        }
    }

    // 5b2. Unreal II clips that cannot stand in their UT2004 slot give way to
    // stock's clip moved onto the skeleton (5c3). Its engine twists the chest
    // to the aim and blends held poses; UT2004 plays each clip as it is. Here:
    // movement loops whose stride would need over 1.5x or under 0.67x speed
    // to keep the feet from sliding (a patrol walk at 2x is a waddle). Other
    // UE2 games' sets get the same test (U2XMP's long strides at half pace).
    let mut unfit: Vec<(String, String)> = Vec::new();
    // Movement loops that ended up being stock's clip on this skeleton.
    let mut stock_loops: Vec<String> = Vec::new();
    let replace_unfit =
        calibrate_motion && matches!(bundle.game, SourceGame::Unreal2 | SourceGame::Ue2Generic);
    // Unreal II keeps every one of its own clips (owner 2026-12-12: "original
    // from unreal 2 for this pack", tweak later): the fit tests below still
    // turn stances and strafing chests round, but nothing gives way to stock.
    let is_unreal2 = matches!(bundle.game, SourceGame::Unreal2);
    let keep_own_clips = opts.keep_source_clips || is_unreal2;
    // Unreal II's own movement loop stays wherever it can be played at
    // UT2004's speed without looking wrong (the owner wants Unreal II's
    // motion wherever possible): a stride needing over 1.65x or under 0.6x
    // speed (a slow backpedal at 2.2x scurries at eight steps a second)
    // gives way to stock's.
    if replace_unfit {
        if let Some((_, ref stock_ch)) = stock_match {
            let subj_rig = Rig::new(&bundle.closure.character.mesh);
            let stock_rig = Rig::new(&stock_ch.mesh);
            for seq in &bundle.closure.character.animations {
                if !STOCK_SPEED_LOOPS
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(&seq.name))
                {
                    continue;
                }
                let Some(stock_seq) = stock_ch
                    .animations
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(&seq.name))
                else {
                    continue;
                };
                if let (Some(v), Some(rv)) = (
                    planted_foot_speed(&subj_rig, seq),
                    planted_foot_speed(&stock_rig, stock_seq),
                ) {
                    let k = rv / v.max(1e-3);
                    if v > 1.0 && rv > 1.0 && !(0.6..=1.65).contains(&k) && !keep_own_clips {
                        unfit.push((seq.name.clone(), format!("stride needs {k:.1}x speed")));
                    }
                }
            }
        }
    }

    // 5c. Match locomotion gait rates to UT2004 pawn speeds (440 run / 176 walk)
    // and populate real footstep notifies on locomotion cycles.
    if calibrate_motion
        && !bundle.closure.character.animations.is_empty()
        && (opts.match_gait_rate || opts.detect_footsteps)
    {
        let mesh_snap = bundle.closure.character.mesh.clone();
        let cal_rig = Rig::new(&mesh_snap);
        let mut gait_adjusted = 0usize;
        let mut notifies_added = 0usize;
        for seq in &mut bundle.closure.character.animations {
            let lower = seq.name.to_ascii_lowercase();
            let target_speed = match lower.as_str() {
                "runf" | "runb" | "runl" | "runr" => Some(440.0f32),
                "walkf" | "walkb" | "walkl" | "walkr" | "crouchf" | "crouchb" | "crouchl"
                | "crouchr" => Some(176.0f32),
                _ => None,
            };
            if let Some(speed) = target_speed {
                if opts.match_gait_rate {
                    if let Some((_, factor)) = match_locomotion_gait_rate(&cal_rig, seq, speed) {
                        if (factor - 1.0).abs() >= 0.05 {
                            gait_adjusted += 1;
                        }
                    }
                }
                filter_notifies(seq);
                if opts.detect_footsteps {
                    notifies_added += add_footsteps(&cal_rig, seq);
                }
            }
        }
        if gait_adjusted > 0 {
            notes.push(format!(
                "matched locomotion gait speed on {gait_adjusted} clip(s) to UT2004 speeds (440/176 UU/s)"
            ));
        }
        if notifies_added > 0 {
            notes.push(format!(
                "detected {notifies_added} real foot-landing AnimNotify_Script event(s)"
            ));
        }
    }

    // 5c2. Fill missing stock core slots (turns, aim/burst, wall dodges, double
    // jumps, weapon switch, hit reactions) from the character's own clips.
    if calibrate_motion {
        let added = fill_core_slots(&mut bundle.closure.character, false);
        if !added.is_empty() {
            notes.push(format!(
                "filled {} missing stock core slots: {}",
                added.len(),
                added.join(", ")
            ));
        }
    }

    // Set in 5c3 for a stock-named skeleton on a body that isn't stock's
    // shape (head well below the top: Unreal II's hunched Kai, Tosc's
    // carapace): it keeps stock's seat moved bone for bone, and the IK seat
    // steps (5d, 5d1), made for human legs and arms, are skipped.
    let mut own_shape_seat = false;

    // 5c3. Moves the source game has no clip for at all (UC2 has no swimming):
    // stock UT2004's clip moved onto the character's skeleton, pose for pose.
    if calibrate_motion {
        if let Some((_, ref stock_ch)) = stock_match {
            let find = |anims: &[crate::ir::IrAnimSequence], n: &str| {
                anims
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(n))
                    .cloned()
            };
            let idle_h = |rig: &Rig<'_>, seq: Option<&crate::ir::IrAnimSequence>| {
                let pts = rig.skin_pawn(&rig.globals_at(seq, 0.0), 1);
                let (lo, hi) = bounds(&pts);
                (hi[2] - lo[2]).max(1.0)
            };
            let mesh_snap = bundle.closure.character.mesh.clone();
            let subj_rig = Rig::new(&mesh_snap);
            let stock_rig = Rig::new(&stock_ch.mesh);
            let s_idle = find(&bundle.closure.character.animations, "Idle_Rest");
            let r_idle = find(&stock_ch.animations, "Idle_Rest");
            let (subj_h, stock_h) = (
                idle_h(&subj_rig, s_idle.as_ref()),
                idle_h(&stock_rig, r_idle.as_ref()),
            );
            let biped_named = shared_bones(&subj_rig, &stock_rig).len() >= 10;
            let head_frac = |rig: &Rig<'_>, seq: Option<&crate::ir::IrAnimSequence>| {
                let g = rig.globals_at(seq, 0.0);
                let (lo, hi) = bounds(&rig.skin_pawn(&g, 1));
                find_joint(rig, "head")
                    .map(|h| (rig.bone_pawn(&g, h)[2] - lo[2]) / (hi[2] - lo[2]).max(1.0))
            };
            own_shape_seat = biped_named
                && matches!(
                    (head_frac(&subj_rig, s_idle.as_ref()), head_frac(&stock_rig, r_idle.as_ref())),
                    (Some(a), Some(b)) if a < b - 0.1
                );
            let is_digitigrade = subj_rig
                .mesh
                .skeleton
                .bones
                .iter()
                .any(|b| b.name.to_ascii_lowercase().contains("horselink"));
            let upright_human = !own_shape_seat
                && !is_digitigrade
                && matches!(
                    (
                        head_frac(&subj_rig, s_idle.as_ref()),
                        head_frac(&stock_rig, r_idle.as_ref())
                    ),
                    (Some(a), Some(b)) if (a - b).abs() <= 0.08
                );
            let r_forearm_down_z = |rig: &Rig<'_>, seq: Option<&crate::ir::IrAnimSequence>| {
                let g = rig.globals_at(seq, 0.0);
                let (e, h) = (find_joint(rig, "relbow")?, find_joint(rig, "rhand")?);
                let d = sub(rig.bone_pawn(&g, h), rig.bone_pawn(&g, e));
                let l = len(d);
                (l > 1e-4).then(|| d[2] / l)
            };
            let hanging_idle_arms = upright_human
                && r_forearm_down_z(&subj_rig, s_idle.as_ref()).is_some_and(|dz| dz < -0.75)
                && r_forearm_down_z(&stock_rig, r_idle.as_ref()).is_some_and(|dz| dz > -0.60);
            let use_delta_retarget = biped_named && !hanging_idle_arms;
            if own_shape_seat {
                bundle
                    .closure
                    .character
                    .animations
                    .retain(|a| !a.name.eq_ignore_ascii_case("Vehicle_Driving"));
            }
            // 5b2 continued, now that 5c2's stand-ins exist: held poses,
            // turned bodies and one-shots far off stock's length. The unfit
            // clips step aside for stock's below, and come back if stock's
            // cannot be moved onto this skeleton.
            let mut set_aside = Vec::new();
            let mut twist_back: Vec<(String, f32)> = Vec::new();
            let mut turn_whole: Vec<(String, f32)> = Vec::new();
            if replace_unfit {
                let run_f = find(&bundle.closure.character.animations, "RunF");
                let stock_run_f = find(&stock_ch.animations, "RunF");
                let is = |list: &[&str], n: &str| list.iter().any(|x| x.eq_ignore_ascii_case(n));
                for seq in &bundle.closure.character.animations {
                    if unfit.iter().any(|(n, _)| n.eq_ignore_ascii_case(&seq.name)) {
                        continue;
                    }
                    let Some(stock_seq) = stock_ch
                        .animations
                        .iter()
                        .find(|a| a.name.eq_ignore_ascii_case(&seq.name))
                    else {
                        continue;
                    };
                    if seq.name.to_ascii_lowercase().starts_with("vehicle") {
                        continue;
                    }
                    if let Some(why) = unfit_for_stock_slot(
                        &subj_rig,
                        seq,
                        run_f.as_ref(),
                        &stock_rig,
                        stock_seq,
                        stock_run_f.as_ref(),
                        is(STOCK_SPEED_LOOPS, &seq.name),
                        is(STOCK_LENGTH_CLIPS, &seq.name),
                        keep_own_clips,
                    ) {
                        // A strafe or backpedal whose whole body turns keeps
                        // its legs and turns its chest back (5c4) when keeping
                        // Unreal II-style clips; otherwise non-U2 sets replace.
                        let deg = |prefix: &str| {
                            why.strip_prefix(prefix)
                                .and_then(|r| r.strip_suffix(" deg"))
                                .and_then(|d| d.parse::<f32>().ok())
                        };
                        if keep_own_clips {
                            if let Some(d) = deg("body turned ") {
                                twist_back.push((seq.name.clone(), d));
                            } else if let Some(d) = deg("stance turned ") {
                                turn_whole.push((seq.name.clone(), d));
                            }
                        } else {
                            unfit.push((seq.name.clone(), why));
                        }
                    }
                }
                // 5c3b. Stances facing off to one side turn round whole.
                if !turn_whole.is_empty() {
                    let mesh = bundle.closure.character.mesh.clone();
                    let rig = Rig::new(&mesh);
                    let mut done = Vec::new();
                    for (name, d) in &turn_whole {
                        if let Some(seq) = bundle
                            .closure
                            .character
                            .animations
                            .iter_mut()
                            .find(|a| a.name.eq_ignore_ascii_case(name))
                        {
                            if turn_whole_clip(&rig, seq, -d) {
                                done.push(format!("{name} {:+.0} deg", -d));
                            }
                        }
                    }
                    if !done.is_empty() {
                        notes.push(format!(
                            "turned {} Unreal II standing clip(s) round to face like stock (the body spun on every stop and start): {}",
                            done.len(),
                            done.join(", ")
                        ));
                    }
                }
                // 5c4. Turn those chests back toward the aim.
                if !twist_back.is_empty() {
                    let mesh = bundle.closure.character.mesh.clone();
                    let rig = Rig::new(&mesh);
                    let mut done = Vec::new();
                    for (name, d) in &twist_back {
                        if let Some(seq) = bundle
                            .closure
                            .character
                            .animations
                            .iter_mut()
                            .find(|a| a.name.eq_ignore_ascii_case(name))
                        {
                            if twist_trunk_back(&rig, seq, -d) {
                                done.push(format!("{name} {:+.0} deg", -d));
                            }
                        }
                    }
                    if !done.is_empty() {
                        notes.push(format!(
                            "turned the chest back toward the aim on {} Unreal II clip(s) whose whole body turns (its engine did this live): {}",
                            done.len(),
                            done.join(", ")
                        ));
                    }
                }
                bundle.closure.character.animations.retain(|a| {
                    let out = unfit.iter().any(|(n, _)| n.eq_ignore_ascii_case(&a.name));
                    if out {
                        set_aside.push(a.clone());
                    }
                    !out
                });
            }
            let mut added = Vec::new();
            let seat: &[&str] = if own_shape_seat {
                &["Vehicle_Driving"]
            } else {
                &[]
            };
            for slot in STOCK_RETARGET_SLOTS.iter().chain(seat) {
                if find(&bundle.closure.character.animations, slot).is_some() {
                    continue;
                }
                let Some(stock_seq) = find(&stock_ch.animations, slot) else {
                    continue;
                };
                // A skeleton named like stock's (Unreal II's Biped rigs) takes
                // stock's motion bone for bone and keeps its own posture;
                // others get their limbs swung to stock's directions.
                let retarget = if own_shape_seat && *slot == "Vehicle_Driving" {
                    retarget_stock_limbs_delta
                } else if use_delta_retarget {
                    retarget_stock_clip_delta
                } else {
                    retarget_stock_clip
                };
                if let Some(r) = retarget(
                    &subj_rig,
                    s_idle.as_ref(),
                    subj_h,
                    &stock_rig,
                    r_idle.as_ref(),
                    &stock_seq,
                    stock_h,
                ) {
                    added.push(if use_delta_retarget {
                        slot.to_string()
                    } else {
                        format!("{slot} (max {:.2} deg off stock)", r.max_segment_error_deg)
                    });
                    let mut seq = r.seq;
                    // Crouching folds a human's knees; a differently built
                    // body sinks through the floor instead. Keep its lowest
                    // point on stock's, frame by frame.
                    // The seat moves only the limbs; lower the body until its
                    // lowest point sits where stock's does.
                    // Step 5e2 does it for the other games' standing clips; a
                    // UT99 body needs it here, on the clips it takes from stock.
                    let unfooted = !stock_footing
                        && opts.floor_grounded_clips
                        && STOCK_FOOTING_CLIPS.contains(slot);
                    if unfooted
                        || own_shape_seat
                            && (slot.starts_with("Crouch") || *slot == "Vehicle_Driving")
                    {
                        let _ =
                            match_stock_floor_track(&subj_rig, &mut seq, &stock_rig, &stock_seq);
                    }
                    if replace_unfit {
                        stock_loops.push(slot.to_string());
                    }
                    bundle.closure.character.animations.push(seq);
                }
            }
            // The own-shape seat has to sit like stock's all the same. Where
            // it does not (heavy armour whose shoulders stand above the
            // head), the usual seat (5d) is built instead.
            if own_shape_seat {
                let seat_fails = verify_character_against_stock(
                    &package_name,
                    &subj_rig,
                    &bundle.closure.character.animations,
                    "stock",
                    &stock_rig,
                    &stock_ch.animations,
                    &VerifyThresholds::default(),
                )
                .checks
                .iter()
                .find(|c| c.name == "vehicles")
                .is_some_and(|c| c.status == CheckStatus::Fail);
                if seat_fails {
                    own_shape_seat = false;
                    bundle
                        .closure
                        .character
                        .animations
                        .retain(|a| !a.name.eq_ignore_ascii_case("Vehicle_Driving"));
                    added.retain(|a| !a.starts_with("Vehicle_Driving"));
                }
            }
            if !added.is_empty() {
                notes.push(format!(
                    "moved {} stock UT2004 clip(s) the source has none of onto the skeleton: {}",
                    added.len(),
                    added.join(", ")
                ));
            }
            // Stand-ins that needed a moved clip (`Crouch_Aimed` from
            // `Crouch`, `Biggun_Aimed` from `Rifle_Aimed`) can fill now.
            let late = fill_core_slots(&mut bundle.closure.character, false);
            if !late.is_empty() {
                notes.push(format!(
                    "filled {} more core slots from the moved clips: {}",
                    late.len(),
                    late.join(", ")
                ));
            }
            // The rest of stock's set (directional jumps, taunts, gestures,
            // idles): xPawn plays them by name, and a missing one leaves the
            // body frozen in its last pose. The seat is step 5d's.
            let mut rest = Vec::new();
            for stock_seq in &stock_ch.animations {
                let slot = stock_seq.name.as_str();
                if slot.to_ascii_lowercase().starts_with("vehicle")
                    || find(&bundle.closure.character.animations, slot).is_some()
                {
                    continue;
                }
                let retarget = if use_delta_retarget {
                    retarget_stock_clip_delta
                } else {
                    retarget_stock_clip
                };
                if let Some(r) = retarget(
                    &subj_rig,
                    s_idle.as_ref(),
                    subj_h,
                    &stock_rig,
                    r_idle.as_ref(),
                    stock_seq,
                    stock_h,
                ) {
                    rest.push(slot.to_string());
                    bundle.closure.character.animations.push(r.seq);
                }
            }
            if !rest.is_empty() {
                notes.push(format!(
                    "moved {} more stock UT2004 clip(s) for the full animation set: {}",
                    rest.len(),
                    rest.join(", ")
                ));
            }
            let late_post = fill_core_slots(&mut bundle.closure.character, true);
            if !late_post.is_empty() {
                notes.push(format!(
                    "filled {} remaining core slots from moved clips: {}",
                    late_post.len(),
                    late_post.join(", ")
                ));
            }
            if !unfit.is_empty() {
                let mut kept = Vec::new();
                for seq in set_aside {
                    if find(&bundle.closure.character.animations, &seq.name).is_none() {
                        kept.push(seq.name.clone());
                        bundle.closure.character.animations.push(seq);
                    }
                }
                notes.push(format!(
                    "{} source clip(s) did not fit their UT2004 slot and gave way to stock's: {}",
                    unfit.len() - kept.len(),
                    unfit
                        .iter()
                        .filter(|(n, _)| !kept.contains(n))
                        .map(|(n, why)| format!("{n} ({why})"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
                if !kept.is_empty() {
                    notes.push(format!(
                        "kept {} unfit source clip(s) stock's could not replace: {}",
                        kept.len(),
                        kept.join(", ")
                    ));
                }
            }
        }
    }

    // No Unreal II agent drives, so a Golem bake needs the seat too.
    let seat_like_stock =
        (calibrate_motion || bake.is_some()) && opts.synthesize_vehicle_seat && !own_shape_seat;

    // 5d. Synthesize two-bone IK seated Vehicle_Driving pose from stock UT2004
    // when missing or when an unseated placeholder fails the vehicle check.
    if seat_like_stock {
        if let Some((_, ref stock_ch)) = stock_match {
            if let Some(stock_veh) = stock_ch
                .animations
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("Vehicle_Driving"))
            {
                let subj_rig = Rig::new(&bundle.closure.character.mesh);
                let stock_rig = Rig::new(&stock_ch.mesh);
                let needs_ik = {
                    let pre = verify_character_against_stock(
                        &package_name,
                        &subj_rig,
                        &bundle.closure.character.animations,
                        "stock",
                        &stock_rig,
                        &stock_ch.animations,
                        &VerifyThresholds::default(),
                    );
                    pre.checks
                        .iter()
                        .find(|c| c.name == "vehicles")
                        .is_some_and(|c| c.status == CheckStatus::Fail)
                };
                if needs_ik {
                    // Start seated Vehicle_Driving IK from the character's own
                    // 100% symmetric, square-shouldered bind pose (`None`) so
                    // rifle-stance torso twist never folds one arm across the chest!
                    let stock_pts = stock_rig.skin_pawn(
                        &stock_rig.globals_at(
                            stock_ch
                                .animations
                                .iter()
                                .find(|a| a.name.eq_ignore_ascii_case("Idle_Rifle")),
                            0.0,
                        ),
                        1,
                    );
                    let (_, shi) = bounds(&stock_pts);
                    let stock_h = (shi[2] - floor_z(&stock_pts)).max(1.0);
                    if let Some(veh_seq) = synthesize_vehicle_driving(
                        &subj_rig, None, target_h, &stock_rig, stock_veh, stock_h,
                    ) {
                        if let Some(existing) = bundle
                            .closure
                            .character
                            .animations
                            .iter_mut()
                            .find(|a| a.name.eq_ignore_ascii_case("Vehicle_Driving"))
                        {
                            *existing = veh_seq;
                        } else {
                            bundle.closure.character.animations.push(veh_seq);
                        }
                        notes.push(
                            "synthesized seated Vehicle_Driving pose via two-bone IK against stock UT2004"
                                .into(),
                        );
                    }
                }
            }
        }
    }

    // 5d1. Seat pose: hands, knees and feet of Vehicle_Driving land where
    // stock's are (pelvis-relative, scaled by Idle_Rest height), frame by frame.
    if seat_like_stock {
        if let Some((_, ref stock_ch)) = stock_match {
            if let Some(stock_seq) = stock_ch
                .animations
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("Vehicle_Driving"))
            {
                let mesh_snap = bundle.closure.character.mesh.clone();
                let subj_rig = Rig::new(&mesh_snap);
                let stock_rig = Rig::new(&stock_ch.mesh);
                let idle_h = |rig: &Rig<'_>, anims: &[crate::ir::IrAnimSequence]| {
                    let idle = anims
                        .iter()
                        .find(|a| a.name.eq_ignore_ascii_case("Idle_Rifle"))
                        .or_else(|| {
                            anims
                                .iter()
                                .find(|a| a.name.eq_ignore_ascii_case("Idle_Rest"))
                        });
                    let pts = rig.skin_pawn(&rig.globals_at(idle, 0.0), 1);
                    let (lo, hi) = bounds(&pts);
                    (hi[2] - lo[2]).max(1.0)
                };
                let subj_h = idle_h(&subj_rig, &bundle.closure.character.animations);
                let stock_h = idle_h(&stock_rig, &stock_ch.animations);
                if let Some(seq) = bundle
                    .closure
                    .character
                    .animations
                    .iter_mut()
                    .find(|a| a.name.eq_ignore_ascii_case("Vehicle_Driving"))
                {
                    if let Some(aligned) =
                        align_vehicle_seat(&subj_rig, seq, subj_h, &stock_rig, stock_seq, stock_h)
                    {
                        *seq = aligned;
                        notes.push(
                            "matched Vehicle_Driving hands, knees and feet to stock UT2004 (pelvis-relative, height-scaled)"
                                .into(),
                        );
                    }
                }
            }
        }
    }

    // 5d2. Seat height: whatever its source, Vehicle_Driving puts the pelvis at
    // stock's seated height above the floor so the driver sits on the seat.
    if seat_like_stock {
        if let Some((_, ref stock_ch)) = stock_match {
            if let Some(stock_seq) = stock_ch
                .animations
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("Vehicle_Driving"))
            {
                let mesh_snap = bundle.closure.character.mesh.clone();
                let subj_rig = Rig::new(&mesh_snap);
                let stock_rig = Rig::new(&stock_ch.mesh);
                let anims = &bundle.closure.character.animations;
                let idle = anims
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case("Idle_Rest"))
                    .cloned();
                let idle_h = |rig: &Rig<'_>, seq: Option<&crate::ir::IrAnimSequence>| {
                    let pts = rig.skin_pawn(&rig.globals_at(seq, 0.0), 1);
                    let (lo, hi) = bounds(&pts);
                    (hi[2] - lo[2]).max(1.0)
                };
                let subj_h = idle_h(&subj_rig, idle.as_ref());
                let stock_h = idle_h(
                    &stock_rig,
                    stock_ch
                        .animations
                        .iter()
                        .find(|a| a.name.eq_ignore_ascii_case("Idle_Rest")),
                );
                if let Some(seq) = bundle
                    .closure
                    .character
                    .animations
                    .iter_mut()
                    .find(|a| a.name.eq_ignore_ascii_case("Vehicle_Driving"))
                {
                    if let Some(dz) = seat_pelvis_height(
                        &subj_rig,
                        seq,
                        idle.as_ref(),
                        subj_h,
                        &stock_rig,
                        stock_seq,
                        stock_h,
                    ) {
                        if dz.abs() >= 0.5 {
                            notes.push(format!(
                                "moved Vehicle_Driving {dz:+.1} UU so the pelvis sits at stock seat height"
                            ));
                        }
                    }
                }
            }
        }
    }

    // 5e. Weapon-hold clips: put both hands where stock holds them, frame by
    // frame (gun hand from the pelvis, support hand from the gun hand, scaled
    // by body height), keeping the rest of the body's motion.
    if calibrate_motion && opts.align_weapon_hold {
        if let Some((_, ref stock_ch)) = stock_match {
            let mesh_snap = bundle.closure.character.mesh.clone();
            let subj_rig = Rig::new(&mesh_snap);
            let stock_rig = Rig::new(&stock_ch.mesh);
            let subj_h = idle_h(&subj_rig, &bundle.closure.character.animations);
            let stock_h = idle_h(&stock_rig, &stock_ch.animations);
            // Stand cocked Unreal II upper bodies up like stock's first, on the
            // standing and gun-holding clips (the hands then go on the gun
            // from shoulders where stock's are). Gated strictly to Unreal II so
            // non-U2 packs keep their existing calibration.
            if matches!(bundle.game, SourceGame::Unreal2) {
                let mut stood = Vec::new();
                let mut bladed: Vec<String> = Vec::new();
                for seq in bundle.closure.character.animations.iter_mut() {
                    let hold = WEAPON_HOLD_CLIPS
                        .iter()
                        .any(|c| c.eq_ignore_ascii_case(&seq.name));
                    if !(hold || is_standing_slot(&seq.name)) {
                        continue;
                    }
                    let Some(stock_seq) = stock_ch
                        .animations
                        .iter()
                        .find(|a| a.name.eq_ignore_ascii_case(&seq.name))
                    else {
                        continue;
                    };
                    // The spine turns about its own joints, above the pelvis, so
                    // one pass gets about two thirds of the way: repeat.
                    let mut first = None;
                    for _ in 0..4 {
                        match straighten_trunk(&subj_rig, seq, &stock_rig, stock_seq, 3.0) {
                            Some(d) => first = first.or(Some(d)),
                            None => break,
                        }
                    }
                    if let Some(d) = first.filter(|d| *d > 6.0) {
                        stood.push(format!("{} {d:.0} deg", seq.name));
                    }
                    // Gun clips: turn the chest so the shoulders stand as side-on
                    // to the gun as stock's (Unreal II's engine turned the chest
                    // to the aim; left square, the hands placed on stock's gun
                    // below cross the arms over the chest).
                    if hold {
                        let gap = |seq: &crate::ir::IrAnimSequence| -> Option<f32> {
                            let a = shoulder_yaw_deg(&stock_rig, stock_seq)?;
                            let b = shoulder_yaw_deg(&subj_rig, seq)?;
                            Some((a - b + 540.0).rem_euclid(360.0) - 180.0)
                        };
                        let start = gap(seq);
                        for _ in 0..4 {
                            let Some(d) = gap(seq).filter(|d| d.abs() > 2.0) else {
                                break;
                            };
                            let before = seq.clone();
                            twist_trunk_back(&subj_rig, seq, d);
                            if gap(seq).is_none_or(|g| g.abs() >= d.abs()) {
                                *seq = before.clone();
                                twist_trunk_back(&subj_rig, seq, -d);
                                if gap(seq).is_none_or(|g| g.abs() >= d.abs()) {
                                    *seq = before;
                                    break;
                                }
                            }
                        }
                        if let (Some(a), Some(b)) = (start, gap(seq)) {
                            if a.abs() > 6.0 {
                                bladed.push(format!("{} {:+.0}->{:+.0} deg", seq.name, a, b));
                            }
                        }
                    }
                }
                if !bladed.is_empty() {
                    notes.push(format!(
                        "turned the chest side-on to the gun like stock's on {} clip(s) (shoulder line gap before->after): {}",
                        bladed.len(),
                        bladed.join(", ")
                    ));
                }
                if !stood.is_empty() {
                    notes.push(format!(
                        "stood the upper body up like stock's on {} clip(s) (Unreal II cocks the hips out under the shoulders): {}",
                        stood.len(),
                        stood.join(", ")
                    ));
                }
            }
            // Shared gun-hand reference: Idle_Rifle frame 0 on both rigs.
            let hand_ref = match (
                find_joint(&subj_rig, "rhand"),
                find_joint(&stock_rig, "rhand"),
            ) {
                (Some(sh), Some(rh)) => {
                    let idle = |anims: &[crate::ir::IrAnimSequence]| {
                        anims
                            .iter()
                            .find(|a| a.name.eq_ignore_ascii_case("Idle_Rifle"))
                            .cloned()
                    };
                    match (
                        idle(&bundle.closure.character.animations),
                        idle(&stock_ch.animations),
                    ) {
                        (Some(si), Some(ri)) => Some((
                            subj_rig.bone_rot_pawn(&subj_rig.globals_at(Some(&si), 0.0), sh),
                            stock_rig.bone_rot_pawn(&stock_rig.globals_at(Some(&ri), 0.0), rh),
                        )),
                        _ => None,
                    }
                }
                _ => None,
            };
            let mut aligned = Vec::new();
            for clip in WEAPON_HOLD_CLIPS {
                let Some(stock_seq) = stock_ch
                    .animations
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(clip))
                else {
                    continue;
                };
                let Some(idx) = bundle
                    .closure
                    .character
                    .animations
                    .iter()
                    .position(|a| a.name.eq_ignore_ascii_case(clip))
                else {
                    continue;
                };
                let seq = &bundle.closure.character.animations[idx];
                if let Some(new_seq) = align_weapon_hold(
                    &subj_rig,
                    seq,
                    subj_h,
                    &stock_rig,
                    stock_seq,
                    stock_h,
                    hand_ref,
                    matches!(bundle.game, SourceGame::Unreal2),
                ) {
                    aligned.push((idx, new_seq));
                }
            }
            if !aligned.is_empty() {
                let names: Vec<String> = aligned.iter().map(|(_, s)| s.name.clone()).collect();
                for (idx, new_seq) in aligned {
                    bundle.closure.character.animations[idx] = new_seq;
                }
                notes.push(format!(
                    "put both hands on the stock UT2004 weapon hold (arm IK, frame by frame) on {}",
                    names.join(", ")
                ));
            }
        }
    }

    // 5e2. Footing: idle, walk, run and turn clips keep their lowest point
    // where stock's is at the same moment of the clip (before timing, so the
    // planted-foot speed below sees the final footing).
    if calibrate_motion && opts.floor_grounded_clips && stock_footing {
        if let Some((_, ref stock_ch)) = stock_match {
            let mesh_snap = bundle.closure.character.mesh.clone();
            let subj_rig = Rig::new(&mesh_snap);
            let stock_rig = Rig::new(&stock_ch.mesh);
            let mut moved = Vec::new();
            for seq in &mut bundle.closure.character.animations {
                if !STOCK_FOOTING_CLIPS
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(&seq.name))
                {
                    continue;
                }
                let Some(stock_seq) = stock_ch
                    .animations
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(&seq.name))
                else {
                    continue;
                };
                if let Some(dz) = match_stock_floor_track(&subj_rig, seq, &stock_rig, stock_seq) {
                    moved.push(format!("{} {dz:.1}", seq.name));
                }
            }
            if !moved.is_empty() {
                notes.push(format!(
                    "matched stock footing frame by frame on {} clip(s) (max shift UU): {}",
                    moved.len(),
                    moved.join(", ")
                ));
            }
        }
    }

    // Ensure every retargeted and IK-solved clip also satisfies antipodal
    // continuity and single-frame spike healing before timing/socket stages.
    if calibrate_motion
        && opts.fix_quat_continuity
        && !bundle.closure.character.animations.is_empty()
    {
        let loops = default_loop_sequences();
        enforce_quat_continuity_and_seams(&mut bundle.closure.character.animations, &loops, false);
    }

    // 5f. Stock timing parity: locomotion loops get stock planted-foot speed,
    // gameplay one-shots get stock length (pose of every frame unchanged).
    if calibrate_motion && opts.match_gait_rate {
        if let Some((_, ref stock_ch)) = stock_match {
            let mesh_snap = bundle.closure.character.mesh.clone();
            let subj_rig = Rig::new(&mesh_snap);
            let stock_rig = Rig::new(&stock_ch.mesh);
            let mut retimed = Vec::new();
            for seq in &mut bundle.closure.character.animations {
                // Frame count the PSA writer will emit (it also counts keys
                // past `num_frames`), so lengths here match the built package.
                let rate = seq.rate.max(0.001);
                let key_frames = seq
                    .tracks
                    .iter()
                    .map(|t| {
                        let by_time = t
                            .times
                            .last()
                            .filter(|x| x.is_finite() && **x >= 0.0)
                            .map_or(1, |x| (x * rate - 1e-3).ceil().max(0.0) as i32 + 1);
                        by_time.max(t.times.len() as i32)
                    })
                    .max()
                    .unwrap_or(1);
                seq.num_frames = seq.num_frames.max(key_frames).max(1);
                let Some(stock_seq) = stock_ch
                    .animations
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(&seq.name))
                else {
                    continue;
                };
                let is = |list: &[&str]| list.iter().any(|n| n.eq_ignore_ascii_case(&seq.name));
                let k = if seq.name.eq_ignore_ascii_case("RunF") {
                    let Some(k) = runf_retime_factor(
                        measure_planted_run_speed(&subj_rig, seq),
                        measure_planted_run_speed(&stock_rig, stock_seq),
                    ) else {
                        continue;
                    };
                    k
                } else if is(STOCK_SPEED_LOOPS) {
                    match (
                        planted_foot_speed(&subj_rig, seq),
                        planted_foot_speed(&stock_rig, stock_seq),
                    ) {
                        (Some(v), Some(rv)) if v > 1.0 && rv > 1.0 => rv / v,
                        _ => continue,
                    }
                } else if is(STOCK_LENGTH_CLIPS) {
                    let d = seq.num_frames as f32 / seq.rate.max(0.001);
                    let rd = stock_seq.num_frames as f32 / stock_seq.rate.max(0.001);
                    if d <= 0.0 || rd <= 0.0 {
                        continue;
                    }
                    d / rd
                } else {
                    continue;
                };
                // A stock loop moved onto a body with shorter legs (heavy
                // armour) takes a shorter stride: split the gap between
                // stepping faster and letting the feet slide, and never step
                // past 1.5x stock's pace.
                let k = if is(STOCK_SPEED_LOOPS)
                    && stock_loops
                        .iter()
                        .any(|n| n.eq_ignore_ascii_case(&seq.name))
                {
                    // Up to a quarter faster or slower it simply keeps pace.
                    if k >= 1.0 {
                        k.sqrt().max(k.min(1.25)).min(1.5)
                    } else {
                        k.sqrt().min(k.max(0.8)).max(0.67)
                    }
                } else {
                    k
                };
                if (k - 1.0).abs() > 0.01 {
                    retime_sequence(seq, k);
                    retimed.push(format!("{} x{k:.2}", seq.name));
                }
            }
            if !retimed.is_empty() {
                notes.push(format!(
                    "matched stock timing (foot speed / length) on {} clip(s): {}",
                    retimed.len(),
                    retimed.join(", ")
                ));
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
            SourceGame::Ut99 => "_UT99",
            SourceGame::Uc1 => "_UC1",
            SourceGame::Uc2 => "_UC2",
            SourceGame::Unreal2 => "_U2",
            SourceGame::Ut3 => "_UT3",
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
            || guess_female(
                &bundle.closure.character.name,
                &bundle.closure.character.mesh.skeleton,
            );
        stock_info.portrait = Some(if is_fem {
            "PlayerPictures.cMercFemaleAA".into()
        } else {
            "PlayerPictures.cMercMaleAD".into()
        });
    }
    // Body tags need only the port rig. Calibrated weapon and effect
    // sockets also need a stock idle pose and a mutable skeleton.
    let reference = stock_match.as_ref().and_then(|(_, stock)| {
        let idle = stock
            .animations
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case("Idle_Rifle"))?;
        Some((stock, idle))
    });
    let ch = &mut bundle.closure.character;
    let sockets = match reference {
        Some((stock, idle)) if calibrate_motion || bake.is_some() => {
            let stock_rig = Rig::new(&stock.mesh);
            let subj_h = idle_h(&Rig::new(&ch.mesh), &ch.animations);
            let stock_h = idle_h(&stock_rig, &stock.animations);
            add_stock_sockets(ch, &stock_rig, idle, subj_h, stock_h)
        }
        _ => body_sockets(&Rig::new(&ch.mesh)),
    };
    for s in sockets {
        bundle
            .attach_tags
            .retain(|t| !t.tag.eq_ignore_ascii_case(&s.tag));
        bundle.attach_tags.push(AttachTag {
            bone: s.bone,
            tag: s.tag,
            rot: s.rot,
        });
    }

    if let Some(report) = bake.as_deref_mut() {
        let (ch, tags) = (&mut bundle.closure.character, &mut bundle.attach_tags);
        match &stock_match {
            Some((_, stock)) => {
                report.stock_arms(ch, stock, tags)?;
                let pruned = report.prune_unused_animations(ch, stock);
                if pruned > 0 {
                    notes.push(format!(
                        "pruned {pruned} unused source animations (kept {} UT2004/runtime clips)",
                        ch.animations.len()
                    ));
                }
            }
            None => super::golem_bake::weapon_socket(ch, tags)?,
        }
        // Sign-only quaternion hemisphere continuity: `-q` and `+q` represent
        // the exact same 3D rotation, so flipping antipodal neighbors preserves
        // Golem parity while eliminating SLERP sign-flip warnings.
        for seq in &mut ch.animations {
            for track in &mut seq.tracks {
                for i in 1..track.rotations.len() {
                    if super::pose::qdot(track.rotations[i - 1], track.rotations[i]) < 0.0 {
                        let q = track.rotations[i];
                        track.rotations[i] = [-q[0], -q[1], -q[2], -q[3]];
                    }
                }
            }
        }
    }

    // Team skins for every skinned slot; the writer keeps the first two.
    let mut team_paths = opts.team_search_paths.clone();
    if let Some(root) = opts.ut2004_root.as_deref() {
        team_paths.push(root.join("Textures").join("PlayerSkins.utx"));
    }
    let search = TextureSearch::new(team_paths);
    let mut team = Vec::new();
    let mut team_skins = Vec::new();
    for (slot, name) in slot_texture_names(&bundle.closure).into_iter().enumerate() {
        let Some(name) = name.filter(|n| !n.starts_with('<')) else {
            continue;
        };
        let own = bundle.closure.textures.get(slot).and_then(Option::as_ref);
        if let Some(t) = resolve_team_skin(&name, own, &search) {
            if !team_skins
                .iter()
                .any(|r: &TeamSkinReport| r.slot_texture.eq_ignore_ascii_case(&name))
            {
                team_skins.push(t.report);
            }
            team.push(SlotTeamSkins {
                slot,
                teams: t.teams,
                neutral: t.neutral,
            });
        }
    }
    if team.is_empty() {
        notes.push(
            "no team skins found in the source; red/blue/green/gold fall back to the neutral skin"
                .into(),
        );
    }
    // Stock slot replacements can introduce more notifies after gait matching.
    if bundle.stock_anim_link.is_none() {
        for seq in &mut bundle.closure.character.animations {
            filter_notifies(seq);
        }
    }
    let mut files = character_files_with_team(
        &bundle.closure,
        &package_name,
        bundle.stock_anim_link.as_ref(),
        &stock_info,
        &team,
    )?;

    // Emit body aliases and calibrated sockets as `MESH ATTACHNAME` after
    // `#exec MESH MODELIMPORT` (always before any future `defaultproperties`).
    let mut emitted_tags = Vec::new();
    if !bundle.attach_tags.is_empty() {
        let uc_path = PathBuf::from(format!("{package_name}/Classes/{package_name}.uc"));
        if let Some(uc_bytes) = files.get_mut(&uc_path) {
            let uc_text = String::from_utf8_lossy(uc_bytes).into_owned();
            let mesh_name = format!("{package_name}Mesh");
            let mut attach_block = String::new();
            for tag in bundle.attach_tags {
                if !super::precision::is_safe_uc_bone_name(&tag.bone) {
                    notes.push(format!(
                        "skipped ATTACHNAME tag {}: unsafe bone name {:?}",
                        tag.tag, tag.bone
                    ));
                    continue;
                }
                let _ = writeln!(
                    attach_block,
                    "#exec MESH ATTACHNAME MESH={mesh_name} BONE=\"{}\" TAG=\"{}\"{}",
                    tag.bone,
                    tag.tag,
                    tag.rot
                        .map(|(y, p, r)| format!(" YAW={y} PITCH={p} ROLL={r} X=0 Y=0 Z=0"))
                        .unwrap_or_default()
                );
                emitted_tags.push(tag);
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
        } else {
            for tag in bundle.attach_tags {
                notes.push(format!(
                    "skipped ATTACHNAME tag {}: missing {}",
                    tag.tag,
                    uc_path.display()
                ));
            }
        }
    }
    if !emitted_tags.is_empty() {
        notes.push(format!(
            "added UT2004 attach points {}",
            emitted_tags
                .iter()
                .map(|t| t.tag.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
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
    // Sex: the generic writer only looks for "Female" in names; use the port's
    // fuller guess (UT99 SGirl/FCommando, UC1 *Fem*, UC2 heroines).
    if guess_female(
        &bundle.closure.character.name,
        &bundle.closure.character.mesh.skeleton,
    ) {
        if let Some(upl_bytes) = files.get_mut(&upl_path) {
            let text = String::from_utf8_lossy(upl_bytes).replace("Sex=Male", "Sex=Female");
            *upl_bytes = text.into_bytes();
        }
    }
    let base_species = files
        .get(&upl_path)
        .and_then(|b| {
            String::from_utf8_lossy(b)
                .split("Species=")
                .nth(1)
                .and_then(|t| t.split(',').next())
                .map(str::to_ascii_lowercase)
        })
        .unwrap_or_default();
    // Own voice: sounds into the package, voice pack, sound group and a
    // species subclass that carries them; the record points at both.
    if let Some(spec) = &opts.voice {
        let upl_text = files
            .get(&upl_path)
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        let species = upl_text
            .split("Species=")
            .nth(1)
            .and_then(|t| t.split(',').next())
            .unwrap_or("xGame.SPECIES_Merc")
            .to_string();
        let female = upl_text.contains("Sex=Female");
        let vb = super::voice::build_voice(
            spec,
            &package_name,
            &species,
            female,
            opts.ut2004_root.as_deref(),
        )?;
        let uc_path = PathBuf::from(format!("{package_name}/Classes/{package_name}.uc"));
        if let Some(uc_bytes) = files.get_mut(&uc_path) {
            let text = String::from_utf8_lossy(uc_bytes).into_owned();
            let at = text.find(";\n").map(|i| i + 2).unwrap_or(text.len());
            *uc_bytes = format!("{}{}{}", &text[..at], vb.imports, &text[at..]).into_bytes();
        }
        if let Some(upl_bytes) = files.get_mut(&upl_path) {
            let text = String::from_utf8_lossy(upl_bytes)
                .replace(
                    &format!("Species={species},"),
                    &format!("Species={},", vb.species),
                )
                .replace(",Menu=", &format!(",Voice=\"{}\",Menu=", vb.voice_class));
            *upl_bytes = text.into_bytes();
        }
        files.extend(vb.files);
        notes.extend(vb.notes);
    }

    add_extra_team_skins(&mut files, &package_name, &upl_path, &mut notes);
    // Own ragdoll from the source game's, fitted to the port (`ka.rs`).
    let own_ragdoll = match opts
        .voice
        .as_ref()
        .and_then(|v| v.fx.as_ref())
        .and_then(|f| f.ragdoll_source.as_ref())
    {
        Some(src) => match build_own_ragdoll(
            &mut files,
            &package_name,
            &upl_path,
            src,
            bake.as_ref().map_or(1., |b| f64::from(b.mesh_rescale)),
            &mut notes,
        ) {
            Ok(b) => b,
            Err(e) => {
                // Build one from the skeleton (a stock one fits a skeleton
                // the source game's own ragdoll does not even less).
                let psk = files
                    .get(&PathBuf::from(format!(
                        "{package_name}/Models/{package_name}.psk"
                    )))
                    .cloned()
                    .unwrap_or_default();
                match super::ka::auto_ragdoll(
                    &super::ka::psk_bones(&psk),
                    &package_name,
                    port_mesh_scale(&files, &package_name),
                ) {
                    Ok(fitted) => {
                        notes.push(format!(
                            "the source game's ragdoll does not fit this skeleton ({e})"
                        ));
                        write_ragdoll(
                            &mut files,
                            &package_name,
                            &upl_path,
                            fitted,
                            "its own skeleton",
                            &mut notes,
                        );
                        true
                    }
                    Err(e2) => {
                        notes.push(format!(
                            "warning: the source game's ragdoll does not fit this skeleton ({e}) and none could be built ({e2})"
                        ));
                        false
                    }
                }
            }
        },
        None => false,
    };
    // Ragdoll: one whose bones the mesh has. On death the engine builds the
    // record's (or species') Karma skeleton and closes the game if a bone is
    // missing (UC2 / UT3 skeletons have none of stock Male2's Bip01 bones).
    if !own_ragdoll {
        let pack = opts
            .voice
            .as_ref()
            .and_then(|v| v.fx.as_ref())
            .and_then(|f| f.ragdoll.clone());
        let mut rags = opts
            .ut2004_root
            .as_deref()
            .map(super::ragdoll::installed)
            .unwrap_or_default();
        // An earlier build of this package may be installed: leave its own
        // ragdoll out, so it is built again, unless the spec asks for it.
        if !pack
            .as_ref()
            .is_some_and(|p| p.eq_ignore_ascii_case(&package_name))
        {
            rags.retain(|r| !r.is_own_of(&package_name));
        }
        if let Some(upl_bytes) = files.get_mut(&upl_path) {
            let text = String::from_utf8_lossy(upl_bytes).into_owned();
            let current = text
                .split("Ragdoll=")
                .nth(1)
                .and_then(|t| t.split([',', ')']).next())
                .map(str::to_string);
            let default = if base_species.ends_with("species_bot") {
                "Bot2"
            } else if text.contains("Sex=Female") {
                "Female2"
            } else {
                "Male2"
            };
            let mut prefer: Vec<&str> = current
                .iter()
                .chain(pack.iter())
                .map(String::as_str)
                .collect();
            prefer.extend([default, "Female2", "Male2"]);
            let bones: Vec<String> = bundle
                .closure
                .character
                .mesh
                .skeleton
                .bones
                .iter()
                .map(|b| b.name.clone())
                .collect();
            let chosen = super::ragdoll::choose(&rags, &bones, &prefer);
            match chosen {
                None if rags.is_empty() && has_stock_ragdoll_bones(&bones) => {}
                // A male record with no Ragdoll= already gets Male2 / Bot2.
                Some(r) if current.is_none() && r.name == default && default != "Female2" => {}
                Some(r) if current.as_deref() != Some(r.name.as_str()) => {
                    let new = match &current {
                        Some(c) => {
                            text.replace(&format!("Ragdoll={c}"), &format!("Ragdoll={}", r.name))
                        }
                        None => text.replace(",Menu=", &format!(",Ragdoll={},Menu=", r.name)),
                    };
                    *upl_bytes = new.into_bytes();
                    notes.push(format!(
                        "ragdoll {} ({}): the mesh has every bone it drives",
                        r.name, r.file
                    ));
                }
                Some(_) => {}
                None => {
                    // A stock ragdoll with a bone the mesh lacks closes the
                    // game on death: build one from the skeleton instead.
                    let why = if rags.is_empty() {
                        "none installed, and the mesh lacks stock Bip01 bones".to_string()
                    } else {
                        prefer
                            .iter()
                            .map(|p| {
                                format!(
                                    "{p} lacks {}",
                                    super::ragdoll::missing(&rags, &bones, p).join("/")
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("; ")
                    };
                    let psk = files
                        .get(&PathBuf::from(format!(
                            "{package_name}/Models/{package_name}.psk"
                        )))
                        .cloned()
                        .unwrap_or_default();
                    match super::ka::auto_ragdoll(
                        &super::ka::psk_bones(&psk),
                        &package_name,
                        port_mesh_scale(&files, &package_name),
                    ) {
                        Ok(fitted) => {
                            notes.push(format!("no installed Karma ragdoll fits this skeleton ({why})"));
                            write_ragdoll(&mut files, &package_name, &upl_path, fitted, "its own skeleton", &mut notes);
                        }
                        Err(e) => notes.push(format!(
                            "warning: no installed Karma ragdoll fits this skeleton ({why}) and none could be built ({e}); UT2004 closes when this character dies"
                        )),
                    }
                }
            }
            if let Some(r) = chosen {
                guard_installed_ragdoll(&mut files, &package_name, &upl_path, r);
            }
        }
    }
    let upl_recs = files
        .get(&upl_path)
        .map(|b| parse_upl(&String::from_utf8_lossy(b)))
        .unwrap_or_default();
    let upl_audit = audit_upl(&upl_recs, &stock_names);

    // 8. Run built-in mathematical proof verification on the calibrated character.
    let thresholds = VerifyThresholds::default();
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
            &thresholds,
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
        attach_tags: emitted_tags,
        upl_audit,
        notes,
        verification,
        team_skins,
    };

    if let Ok(json_bytes) = serde_json::to_vec_pretty(&summary) {
        files.insert(PathBuf::from("port_report.json"), json_bytes);
    }

    Ok(PortOutput {
        summary,
        files,
        character: bundle.closure.character,
    })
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

/// Standing height (UU) of a rig at Idle_Rest frame 0 (bind pose if absent).
fn idle_h(rig: &Rig<'_>, anims: &[crate::ir::IrAnimSequence]) -> f32 {
    let idle = anims
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("Idle_Rest"));
    let pts = rig.skin_pawn(&rig.globals_at(idle, 0.0), 1);
    let (lo, hi) = bounds(&pts);
    (hi[2] - lo[2]).max(1.0)
}

/// A ragdoll asset named `name` for the skeleton of `psk` (imported at
/// `mesh_scale`) from the source game's ragdoll `src`: a UT2004 / UC2 `.ka`,
/// a UE3 package's PhysicsAsset or an Unreal II `.gem` GemRagdoll.
/// `length_ratio`: how much the port lengthened its bones, measured if `None`.
pub fn fit_ragdoll(
    src: &super::voice::RagdollSource,
    psk: &[u8],
    mesh_scale: f64,
    name: &str,
    length_ratio: Option<f64>,
) -> Result<super::ka::Fitted> {
    let bad = |m: String| crate::ParseError::InvalidData {
        offset: 0,
        message: m,
    };
    let ext = |e: &str| {
        src.ka
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case(e))
    };
    let bones = super::ka::psk_bones(psk);
    let doc = if ext("gem") {
        // Unreal II: a GemRagdoll for the port's own (Golem) skeleton.
        let raw = std::fs::read(&src.ka)
            .map_err(|e| bad(format!("ragdoll source {}: {e}", src.ka.display())))?;
        let skel = match &src.skeleton {
            Some(p) => {
                let bytes =
                    std::fs::read(p).map_err(|e| bad(format!("skeleton {}: {e}", p.display())))?;
                Some(
                    crate::assets::golem::golem_bind_bones(&bytes)
                        .filter(|bones| !bones.is_empty())
                        .ok_or_else(|| bad(format!("no bind bones in {}", p.display())))?,
                )
            }
            None => crate::assets::golem::golem_bind_bones(&raw),
        };
        vec![super::ka::named_golem_ragdoll(
            &raw,
            skel.as_deref(),
            &bones,
            length_ratio,
            Some(&src.asset),
        )
        .map_err(bad)?]
    } else if ext("ka") {
        let text = std::fs::read(&src.ka)
            .map_err(|e| bad(format!("ragdoll source {}: {e}", src.ka.display())))?;
        super::ka::parse(&String::from_utf8_lossy(&text))
    } else {
        // A UE3 package: its PhysicsAsset.
        let (pkg, data) = crate::package::Package::open(&src.ka)?;
        crate::assets::ue3::physics::read_all(&pkg, &data)
            .iter()
            .filter(|pa| pa.name.eq_ignore_ascii_case(&src.asset))
            .map(super::ka::from_physics_asset)
            .collect()
    };
    let asset = super::ka::find_asset(&doc, &src.asset)
        .ok_or_else(|| bad(format!("no ragdoll {} in {}", src.asset, src.ka.display())))?;
    super::ka::fit(
        &bones,
        &super::ka::FitRequest {
            source: Some(asset),
            chains: src.chains.clone(),
            name: name.to_string(),
            mesh_scale,
        },
    )
    .map_err(bad)
}

/// The port mesh's import scale (`#exec MESH SCALE` in its class).
fn port_mesh_scale(files: &HashMap<PathBuf, Vec<u8>>, pkg: &str) -> f64 {
    files
        .get(&PathBuf::from(format!("{pkg}/Classes/{pkg}.uc")))
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default()
        .lines()
        .find(|l| l.starts_with("#exec MESH SCALE"))
        .and_then(|l| l.split(" X=").nth(1))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(1.0)
}

/// Write `KarmaData/<Pkg>.ka` from `src` and point the record at it.
fn build_own_ragdoll(
    files: &mut HashMap<PathBuf, Vec<u8>>,
    pkg: &str,
    upl_path: &Path,
    src: &super::voice::RagdollSource,
    length_ratio: f64,
    notes: &mut Vec<String>,
) -> Result<bool> {
    let psk = files
        .get(&PathBuf::from(format!("{pkg}/Models/{pkg}.psk")))
        .ok_or_else(|| crate::ParseError::InvalidData {
            offset: 0,
            message: "port has no .psk".into(),
        })?;
    let fitted = fit_ragdoll(
        src,
        psk,
        port_mesh_scale(files, pkg),
        pkg,
        Some(length_ratio),
    )?;
    let from = format!(
        "{} {}",
        src.ka.file_name().and_then(|n| n.to_str()).unwrap_or("?"),
        src.asset
    );
    write_ragdoll(files, pkg, upl_path, fitted, &from, notes);
    Ok(true)
}

/// Team skins and ragdolls share the species class with any custom voice.
fn ensure_species(files: &mut HashMap<PathBuf, Vec<u8>>, pkg: &str, upl_path: &Path) -> PathBuf {
    let path = PathBuf::from(format!("{pkg}/Classes/{pkg}Species.uc"));
    if files.contains_key(&path) {
        return path;
    }
    if let Some(upl) = files.get_mut(upl_path) {
        let text = String::from_utf8_lossy(upl);
        let base = text
            .split("Species=")
            .nth(1)
            .and_then(|s| s.split(',').next())
            .unwrap_or("xGame.SPECIES_Merc");
        let parent = base.rsplit('.').next().unwrap_or(base);
        let stub = format!("// Generated by Unrealizer.\nclass {pkg}Species extends {parent};\n\ndefaultproperties\n{{\n}}\n");
        *upl = text
            .replace(
                &format!("Species={base},"),
                &format!("Species={pkg}.{pkg}Species,"),
            )
            .into_bytes();
        files.insert(path.clone(), stub.into_bytes());
    }
    path
}

fn has_stock_ragdoll_bones(bones: &[String]) -> bool {
    [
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
    ]
    .iter()
    .all(|name| bones.iter().any(|b| b.eq_ignore_ascii_case(name)))
}

/// If any material slot >= 2 has imported team skins (`<tex>_0.tga`),
/// teach `{package_name}Species` to swap `Skins[slot]` in `SetTeamSkin`
/// (stock `SpeciesType.SetTeamSkin` only swaps slots 0 and 1; `Setup`
/// already invokes `SetTeamSkin` with the resolved team).
pub(super) fn add_extra_team_skins(
    files: &mut HashMap<PathBuf, Vec<u8>>,
    package_name: &str,
    upl_path: &Path,
    notes: &mut Vec<String>,
) {
    let uc_path = PathBuf::from(format!("{package_name}/Classes/{package_name}.uc"));
    let extra_team_slots: Vec<(usize, String)> = files
        .get(&uc_path)
        .map(|b| {
            String::from_utf8_lossy(b)
                .lines()
                .filter_map(|line| {
                    let rest = line.strip_prefix("#exec MESHMAP SETTEXTURE ")?;
                    let num: usize = rest
                        .split_whitespace()
                        .find_map(|tok| tok.strip_prefix("NUM="))?
                        .parse()
                        .ok()?;
                    if num < 2 {
                        return None;
                    }
                    let tex = rest
                        .split_whitespace()
                        .find_map(|tok| tok.strip_prefix("TEXTURE="))?;
                    let team0 = PathBuf::from(format!("{package_name}/Textures/{tex}_0.tga"));
                    files.contains_key(&team0).then(|| (num, tex.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    if !extra_team_slots.is_empty() {
        let sp_path = ensure_species(files, package_name, upl_path);
        if let Some(sp_bytes) = files.get_mut(&sp_path) {
            let mut sp_text = String::from_utf8_lossy(sp_bytes).into_owned();
            let mut apply_body = String::from(
                "simulated static function ApplyExtraSkins(xPawn P, int TeamNum)\n{\n    local Material M;\n    if (TeamNum >= 0 && TeamNum < 4)\n    {\n",
            );
            for (slot, tex) in &extra_team_slots {
                let _ = writeln!(
                    apply_body,
                    "        M = Material(DynamicLoadObject(\"{package_name}.Skins.{tex}_\"$TeamNum, class'Material', true));\n        if (M != None)\n            P.Skins[{slot}] = M;"
                );
            }
            apply_body.push_str("    }\n    else\n    {\n");
            for (slot, tex) in &extra_team_slots {
                let _ = writeln!(
                    apply_body,
                    "        M = Material(DynamicLoadObject(\"{package_name}.Skins.{tex}\", class'Material', true));\n        if (M != None)\n            P.Skins[{slot}] = M;"
                );
            }
            apply_body.push_str(
                "    }\n}\n\nsimulated static function SetTeamSkin(xPawn P, xUtil.PlayerRecord rec, int TeamNum)\n{\n    Super.SetTeamSkin(P, rec, TeamNum);\n    ApplyExtraSkins(P, TeamNum);\n}\n\n",
            );
            if let Some(pos) = sp_text.find("defaultproperties") {
                sp_text.insert_str(pos, &apply_body);
            }
            *sp_bytes = sp_text.into_bytes();
            notes.push(format!(
                "extended {package_name}Species.SetTeamSkin for {} extra team-skinned slot(s): {}",
                extra_team_slots.len(),
                extra_team_slots
                    .iter()
                    .map(|(s, t)| format!("Skins[{s}]={t}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
}

pub(super) fn guard_installed_ragdoll(
    files: &mut HashMap<PathBuf, Vec<u8>>,
    pkg: &str,
    upl_path: &Path,
    rag: &super::ragdoll::Ragdoll,
) {
    if rag.name.eq_ignore_ascii_case(pkg) || rag.bones.iter().any(|b| !b.starts_with("bip01 ")) {
        guard_ragdoll(files, pkg, upl_path, &rag.name);
    }
}

fn guard_ragdoll(files: &mut HashMap<PathBuf, Vec<u8>>, pkg: &str, upl_path: &Path, name: &str) {
    let path = ensure_species(files, pkg, upl_path);
    if let Some(species) = files.get_mut(&path) {
        let text = String::from_utf8_lossy(species);
        if !text.contains("function bool Setup(") {
            let setup = super::voice::species_setup(name, "", "");
            *species = text
                .replace("defaultproperties", &format!("{setup}\ndefaultproperties"))
                .into_bytes();
        } else if name != pkg {
            // Voice classes already include the guard in their effect setup.
            *species = text
                .replace(
                    &format!("P.RagdollOverride ~= \"{pkg}\""),
                    &format!("P.RagdollOverride ~= \"{name}\""),
                )
                .into_bytes();
        }
    }
}

/// Write a fitted ragdoll as `KarmaData/<Pkg>.ka` and set the record's
/// `Ragdoll=` to it.
pub(super) fn write_ragdoll(
    files: &mut HashMap<PathBuf, Vec<u8>>,
    pkg: &str,
    upl_path: &Path,
    fitted: super::ka::Fitted,
    from: &str,
    notes: &mut Vec<String>,
) {
    notes.extend(fitted.notes);
    notes.push(format!(
        "ragdoll {pkg} (KarmaData/{pkg}.ka): {} parts from {from}",
        fitted.parts
    ));
    files.insert(
        PathBuf::from(format!("KarmaData/{pkg}.ka")),
        super::ka::write_file(std::slice::from_ref(&fitted.asset)).into_bytes(),
    );
    guard_ragdoll(files, pkg, upl_path, pkg);
    if let Some(upl) = files.get_mut(upl_path) {
        let t = String::from_utf8_lossy(upl).into_owned();
        let t = match t
            .split("Ragdoll=")
            .nth(1)
            .and_then(|r| r.split([',', ')']).next())
        {
            Some(old) => t.replace(&format!("Ragdoll={old}"), &format!("Ragdoll={pkg}")),
            None => t.replace(",Menu=", &format!(",Ragdoll={pkg},Menu=")),
        };
        *upl = t.into_bytes();
    }
}

/// Clamp `RunF` retime multiplier cleanly and skip in-place / lateral clips (`<= 20 UU/s`).
fn runf_retime_factor(
    subj_speed: Option<(f32, usize)>,
    stock_speed: Option<(f32, usize)>,
) -> Option<f32> {
    match (subj_speed, stock_speed) {
        (Some((v, _)), Some((rv, _))) if v > 20.0 && rv > 20.0 => Some((rv / v).clamp(0.4, 2.8)),
        _ => None,
    }
}

#[cfg(test)]
mod fill_tests {
    use super::*;
    use crate::ir::{IrAnimSequence, IrCharacter, IrSkeletalMesh};

    fn clip(name: &str) -> IrAnimSequence {
        IrAnimSequence {
            name: name.into(),
            rate: 30.0,
            num_frames: 1,
            tracks: Vec::new(),
            curves: Vec::new(),
            notifies: Vec::new(),
        }
    }

    fn character(clips: &[&str]) -> IrCharacter {
        let mesh = IrSkeletalMesh::new("Bot");
        IrCharacter {
            name: "Bot".into(),
            skeleton: mesh.skeleton.clone(),
            mesh,
            animations: clips.iter().map(|n| clip(n)).collect(),
            external_animation: None,
            source: None,
        }
    }

    fn has(ch: &IrCharacter, n: &str) -> bool {
        ch.animations.iter().any(|a| a.name.eq_ignore_ascii_case(n))
    }

    fn body_bundle(joints: &[(&str, &str, i32)]) -> PortSourceBundle {
        use crate::ir::closure::{CharacterClosure, CharacterSource};
        use crate::ir::{IrBone, IrInfluence, IrMeshMaterial, IrMeshSection, IrVertex};

        let mut ch = character(&["Idle_Rifle"]);
        ch.skeleton.add_bone(IrBone::new("Bip01 Spine", -1));
        for &(_, name, parent) in joints {
            let bone = ch.skeleton.add_bone(IrBone::new(name, parent)) as u32;
            let mut v = IrVertex::new([0., (bone % 2) as f32, bone as f32], [0.; 2]);
            v.influences.push(IrInfluence { bone, weight: 1. });
            ch.mesh.add_vertex(v);
        }
        ch.mesh.indices = (0..joints.len() as u32).collect();
        ch.mesh.materials.push(IrMeshMaterial::default());
        ch.mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: ch.mesh.indices.len() as u32,
        });
        ch.sync_mesh_skeleton();
        PortSourceBundle {
            game: SourceGame::Unreal2,
            closure: CharacterClosure::new(
                CharacterSource::Unreal2Golem {
                    path: "Test.gem".into(),
                    blueprint: None,
                },
                ch,
            ),
            attach_tags: vec![],
            stock_anim_link: None,
            notes: vec![],
        }
    }

    fn custom_bundle() -> PortSourceBundle {
        let mut bundle = body_bundle(&[
            ("", "spine", 0),
            ("", "neck", 1),
            ("", "head", 2),
            ("", "arm", 1),
            ("", "hand", 4),
            ("", "leg", 0),
        ]);
        let ch = &mut bundle.closure.character;
        ch.skeleton.bones[0].name = "root".into();
        for b in &mut ch.skeleton.bones[1..] {
            b.bind_translation = [0., 0., 20.];
        }
        ch.sync_mesh_skeleton();
        bundle
    }

    #[test]
    fn no_installed_ragdolls_builds_a_guarded_body() {
        let dir = super::super::test_dir("empty-karma");
        std::fs::create_dir(dir.join("KarmaData")).unwrap();
        for root in [None, Some(dir.clone())] {
            let mut opts = PortOptions::new("Hero");
            opts.ut2004_root = root;
            let out = port_bundle_to_ut2004(custom_bundle(), &opts).unwrap();
            assert!(out.files.contains_key(Path::new("KarmaData/Hero.ka")));
            let upl = String::from_utf8_lossy(&out.files[Path::new("System/Hero.upl")]);
            assert!(
                upl.contains("Ragdoll=Hero") && upl.contains("Species=Hero.HeroSpecies"),
                "{upl}"
            );
            let stub =
                String::from_utf8_lossy(&out.files[Path::new("Hero/Classes/HeroSpecies.uc")]);
            assert!(stub.starts_with("// Generated by Unrealizer."));
            assert!(stub.contains("P.SkeletonMesh = None"));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reused_custom_ragdoll_guards_the_selected_id_with_or_without_voice() {
        let dir = super::super::test_dir("reuse-karma");
        std::fs::create_dir(dir.join("KarmaData")).unwrap();
        let mut opts = PortOptions::new("Hero");
        let first = port_bundle_to_ut2004(custom_bundle(), &opts).unwrap();
        let pack = String::from_utf8_lossy(&first.files[Path::new("KarmaData/Hero.ka")]);
        opts.ut2004_root = Some(dir.clone());
        for name in ["Hero", "Shared"] {
            std::fs::write(
                dir.join("KarmaData/Hero.ka"),
                pack.replace("id=\"Hero\"", &format!("id=\"{name}\"")),
            )
            .unwrap();
            for voice in [false, true] {
                opts.voice = voice
                    .then(|| serde_json::from_str(r#"{"voice_name":"Test","sounds":{}}"#).unwrap());
                let out = port_bundle_to_ut2004(custom_bundle(), &opts).unwrap();
                // Its own ragdoll is built again, another one is used as it is.
                assert_eq!(
                    out.files.contains_key(Path::new("KarmaData/Hero.ka")),
                    name == "Hero"
                );
                let upl = String::from_utf8_lossy(&out.files[Path::new("System/Hero.upl")]);
                assert!(
                    upl.contains(&format!("Ragdoll={name}"))
                        && upl.contains("Species=Hero.HeroSpecies"),
                    "{upl}"
                );
                let sp =
                    String::from_utf8_lossy(&out.files[Path::new("Hero/Classes/HeroSpecies.uc")]);
                assert!(sp.contains(&format!("P.RagdollOverride ~= \"{name}\"")));
                assert_eq!(sp.matches("P.SkeletonMesh = None").count(), 1);
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fallback_portrait_matches_record_sex() {
        for (name, sex) in [
            ("SGirl", "Female"),
            ("FCommando", "Female"),
            ("Hero", "Male"),
        ] {
            let mut bundle = custom_bundle();
            bundle.closure.character.name = name.into();
            let out = port_bundle_to_ut2004(bundle, &PortOptions::new("Hero")).unwrap();
            let upl = String::from_utf8_lossy(&out.files[Path::new("System/Hero.upl")]);
            assert!(upl.contains(&format!("Sex={sex}")), "{upl}");
            assert!(
                upl.contains(&format!("Portrait=PlayerPictures.cMerc{sex}")),
                "{upl}"
            );
        }
    }

    #[test]
    fn package_name_reserves_the_sound_group_suffix() {
        assert!(check_port_name(&"A".repeat(53)).is_ok());
        let err = port_bundle_to_ut2004(custom_bundle(), &PortOptions::new("A".repeat(54)))
            .err()
            .unwrap();
        assert!(err.to_string().contains("53"));
    }

    #[test]
    fn explicit_skeleton_must_supply_bind_bones() {
        let dir = super::super::test_dir("explicit-bind");
        let skeleton = dir.join("Missing.gem");
        let src = super::super::voice::RagdollSource {
            ka: dir.join("Rag.gem"),
            skeleton: Some(skeleton.clone()),
            ..Default::default()
        };
        std::fs::write(&src.ka, []).unwrap();
        for present in [false, true] {
            if present {
                std::fs::write(&skeleton, b"invalid").unwrap();
            }
            let err = fit_ragdoll(&src, &[], 1., "Hero", None).unwrap_err();
            assert!(err.to_string().contains(&skeleton.display().to_string()));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unrelated_events_do_not_suppress_footsteps() {
        let bundle = body_bundle(&[("", "Bip01 L Foot", 0), ("", "Bip01 R Foot", 0)]);
        let rig = Rig::new(&bundle.closure.character.mesh);
        let mut seq = clip("RunF");
        seq.rate = 4.;
        seq.num_frames = 4;
        for bone in 1..=2 {
            seq.tracks.push(crate::ir::IrBoneTrack {
                bone,
                times: vec![0., 0.25, 0.5, 0.75],
                translations: (0..4)
                    .map(|i| [0., 0., if i == bone { 0. } else { 10. }])
                    .collect(),
                rotations: vec![super::super::pose::Q_IDENTITY; 4],
                scales: vec![],
            });
        }
        seq.notifies.push(crate::ir::IrAnimNotify {
            time: 0.375,
            function: "PlayBreath".into(),
        });
        assert_eq!(add_footsteps(&rig, &mut seq), 2);
        assert_eq!(seq.notifies[1].function, "PlayBreath");
        seq.notifies.pop();
        assert_eq!(add_footsteps(&rig, &mut seq), 0);
    }

    #[test]
    fn placeholder_notifies_leave_room_for_footstep_detection() {
        let notify = |function: &str| crate::ir::IrAnimNotify {
            time: 0.0,
            function: function.into(),
        };
        let mut seq = clip("RunF");
        seq.notifies = ["", "None", "nOnE", " "].map(notify).into();
        filter_notifies(&mut seq);
        assert!(seq.notifies.is_empty());

        let mut bundle = body_bundle(&[
            ("spine", "Bip01 Spine1", 0),
            ("head", "Bip01 Head", 1),
            ("lthigh", "Bip01 L Thigh", 0),
        ]);
        bundle.closure.character.animations[0].notifies =
            vec![notify("None"), notify("PlayFootStepRight")];
        let out = port_bundle_to_ut2004(bundle, &PortOptions::new("Test")).unwrap();
        let uc = String::from_utf8_lossy(&out.files[Path::new("Test/Classes/Test.uc")]);
        assert!(!uc.contains("FUNCTION=None"));
        assert!(uc.contains("FUNCTION=PlayFootStepRight"));
    }

    #[test]
    fn report_only_claims_emitted_attach_tags() {
        let bundle = body_bundle(&[
            ("spine", "Bip01 Spine1", 0),
            ("head", "Bip01 Head", 1),
            ("lthigh", "mixamorig:LeftUpLeg", 0),
        ]);
        let out = port_bundle_to_ut2004(bundle, &PortOptions::new("Test")).unwrap();
        let uc = String::from_utf8_lossy(&out.files[Path::new("Test/Classes/Test.uc")]);
        assert!(!uc.contains("TAG=\"lthigh\""));
        assert!(uc.contains("TAG=\"head\""));
        let tags = &out.summary.attach_tags;
        assert_eq!(tags.len(), uc.matches("#exec MESH ATTACHNAME").count());
        assert!(tags
            .iter()
            .all(|t| uc.contains(&format!("TAG=\"{}\"", t.tag))));
        let notes = &out.summary.notes;
        assert!(
            notes.iter().any(
                |n| n.contains("skipped ATTACHNAME tag lthigh: unsafe bone name")
                    && n.contains("mixamorig:LeftUpLeg")
            ),
            "{notes:?}"
        );
        let added = notes.iter().find(|n| n.contains("attach points")).unwrap();
        assert!(added.contains("head") && !added.contains("lthigh"));
    }

    #[test]
    fn staged_port_registers_voice_and_attaches_body_tags_to_weighted_joints() {
        let joints = [
            ("spine", "Bip01 Spine1", 0),
            ("head", "Bip01 Head", 1),
            ("lthigh", "Bip01 L Thigh", 0),
            ("rthigh", "Bip01 R Thigh", 0),
            ("lfarm", "Bip01 L Forearm", 1),
            ("rfarm", "Bip01 R Forearm", 1),
        ];
        let bundle = body_bundle(&joints);
        let mut opts = PortOptions::new("Test");
        opts.voice = Some(serde_json::from_str(
            r#"{"voice_name":"Test Voice","voice_base":"XGame.MercFemaleVoice","gender":"female","sounds":{}}"#
        ).unwrap());
        let out = port_bundle_to_ut2004(bundle, &opts).unwrap();
        let file = |path: &str| String::from_utf8_lossy(&out.files[Path::new(path)]);
        let uc = file("Test/Classes/Test.uc");
        for (tag, bone, _) in joints {
            assert!(
                uc.contains(&format!(
                    "MESH ATTACHNAME MESH=TestMesh BONE=\"{bone}\" TAG=\"{tag}\""
                )),
                "{uc}"
            );
        }
        let upl = file("System/Test.upl");
        assert!(upl.contains("Race=\"Human\",BotUse=3"));
        assert!(upl.contains("Voice=\"Test.TestVoice\""));
        let voice = file("Test/Classes/TestVoice.uc");
        assert!(voice.contains("extends XGame.MercFemaleVoice;"));
        assert!(voice.contains("VoiceGender=VG_Female"));
        assert!(file("System/Test.int").contains("Description=\"Test Voice\""));
    }

    #[test]
    fn taunt_and_idle_character_cross_fill_only_in_the_final_pass() {
        let mut ch = character(&["Gesture_Taunt01", "Idle_Character01", "Idle_Rest"]);
        fill_core_slots(&mut ch, false);
        assert!(!has(&ch, "Gesture_Taunt02") && !has(&ch, "Idle_Character02"));
        fill_core_slots(&mut ch, true);
        for n in [
            "Gesture_Taunt02",
            "Gesture_Taunt03",
            "Idle_Character02",
            "Idle_Character03",
        ] {
            assert!(has(&ch, n), "{n}");
        }
    }

    #[test]
    fn final_fill_never_replaces_an_existing_clip() {
        let mut ch = character(&["Gesture_Taunt01", "Gesture_Taunt02"]);
        let before = ch.animations.len();
        let added = fill_core_slots(&mut ch, true);
        assert!(!added.iter().any(|a| a == "Gesture_Taunt02"));
        assert!(ch.animations.len() >= before);
    }

    #[test]
    fn runf_retime_factor_clamps_and_skips_low_forward_speed() {
        assert_eq!(runf_retime_factor(Some((20.0, 4)), Some((400.0, 4))), None);
        assert_eq!(runf_retime_factor(Some((100.0, 4)), Some((15.0, 4))), None);
        assert_eq!(runf_retime_factor(None, Some((400.0, 4))), None);
        assert_eq!(
            runf_retime_factor(Some((50.0, 4)), Some((400.0, 4))),
            Some(2.8)
        );
        assert_eq!(
            runf_retime_factor(Some((1000.0, 4)), Some((100.0, 4))),
            Some(0.4)
        );
        let k = runf_retime_factor(Some((200.0, 4)), Some((400.0, 4))).unwrap();
        assert!((k - 2.0).abs() < 1e-6);
    }
}
