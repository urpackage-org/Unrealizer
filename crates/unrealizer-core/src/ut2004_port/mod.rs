// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Mathematical calibration and built-in verification for porting characters
//! into Unreal Tournament 2004.
//!
//! This module is the shared Phase 1 foundation described in
//! `docs/superpowers/specs/2026-12-09-ut2004-mathematical-character-porting.md`:
//!
//! - [`pose`]: Exact UE2 forward kinematics, pawn-space transform
//!   (`RotOrigin * (MeshScale * (v - MeshOrigin))`), linear-blend skinning,
//!   bounds, and robust floor measurement.
//! - [`calibrate`]: Closed-form and least-squares calibration solvers for
//!   quaternion continuity & loop seams, standing scale & floor contact,
//!   grounded clip root lift, `Bone_weapon` / akimbo `'bip01 l hand'` basis
//!   alignment, and Karma `.ka` lowercase bone-ID sanitization.
//! - [`upl`]: `.upl` player-record parser and retail-3369 hygiene checker
//!   (`Menu=""` lock check, duplicate and stock name collision detection).
//! - [`verify`]: Built-in mathematical verifier (folding core `portcheck`
//!   checks into `unrealizer-core`): height, floor contact, weapon grip,
//!   vehicle seat fit, animation continuity/seams, `FMeshMaterial` identity
//!   routing, and static retail 3369 import safety.

pub mod adapters;
pub mod calibrate;
pub mod port;
pub mod pose;
pub mod upl;
pub mod verify;

pub use adapters::{
    detect_ue2_source_game, load_uc1_source, load_uc2_source, load_ue2_port_source,
    merge_head_closure_into_body, unique_animation_names, AttachTag, PortSourceBundle, SourceGame,
};
pub use calibrate::{
    audit_quat_continuity, enforce_quat_continuity_and_seams, floor_grounded_sequence,
    lowercase_karma_bone_ids, solve_scale_and_floor, solve_weapon_and_akimbo_basis,
    QuatAuditReport, ScaleFloorSolution, WeaponBasisSolution,
};
pub use port::{port_bundle_to_ut2004, PortCalibrationSummary, PortOptions, PortOutput};
pub use pose::{bounds, fk, floor_z, PawnXf, Rig, Xf, Q, V3};
pub use upl::{audit_upl, parse_upl, PlayerRecord, UplAudit};
pub use verify::{
    check_retail_3369_imports, verify_character_against_stock, verify_package_against_install,
    verify_skeletal_mesh_materials, CheckItem, CheckStatus, ImportAudit, MaterialRoutingAudit,
    PortVerifyReport, VerifyThresholds,
};
