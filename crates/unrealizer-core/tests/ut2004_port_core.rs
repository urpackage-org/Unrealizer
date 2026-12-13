// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Integration tests for `unrealizer_core::ut2004_port` on real UE2 packages.

use unrealizer_core::assets::ue2;
use unrealizer_core::package::Package;
use unrealizer_core::ut2004_port::calibrate::default_loop_sequences;
use unrealizer_core::ut2004_port::{
    audit_quat_continuity, bounds, enforce_quat_continuity_and_seams, floor_z,
    solve_scale_and_floor, solve_weapon_and_akimbo_basis, verify_character_against_stock,
    verify_skeletal_mesh_materials, CheckStatus, Rig, VerifyThresholds,
};

fn human_female() -> Option<Vec<u8>> {
    let path =
        unrealizer_core::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), "HumanFemaleA.ukx")?;
    Some(std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display())))
}

#[test]
fn real_ue2_humanfemalea_calibrates_and_self_verifies() {
    let Some(bytes) = human_female() else {
        return;
    };
    let pkg = Package::parse(&bytes).expect("parse HumanFemaleA.ukx");
    let mut character = ue2::read_character(&pkg, &bytes).expect("read character");
    assert!(character.external_animation.is_none());

    // Read animations explicitly via read_animation_set and confirm count parity.
    let anim_name = ue2::mesh_animation_name(&pkg, &bytes, &character.name)
        .expect("mesh_animation_name")
        .expect("embedded MeshAnimation");
    let anim_set = ue2::read_animation_set(&pkg, &bytes, &anim_name, &character.skeleton)
        .expect("read_animation_set");
    assert_eq!(anim_set.len(), character.animations.len());

    // Binary FMeshMaterial routing check must pass on stock HumanFemaleA.
    let mat_audit = verify_skeletal_mesh_materials(&bytes).expect("verify materials");
    assert!(mat_audit.meshes_checked >= 1);
    assert!(
        mat_audit.broken_meshes.is_empty(),
        "unexpected broken materials: {:?}",
        mat_audit.broken_meshes
    );

    // Solve scale & floor against target 92.0 UU / -44.0 UU floor and verify exact hit.
    let idle = character
        .animations
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("Idle_Rifle"));
    let sol = solve_scale_and_floor(&character.mesh, idle, 92.0, -44.0, [0, 0, 0])
        .expect("solve_scale_and_floor");
    let cal_rig = Rig::with_placement(&character.mesh, Some(sol.placement()));
    let pts = cal_rig.skin_pawn(&cal_rig.globals_at(idle, 0.0), 1);
    let (_, hi) = bounds(&pts);
    let lo_z = floor_z(&pts);
    assert!((lo_z - (-44.0)).abs() < 1e-2, "floor_z {lo_z}");
    assert!(
        ((hi[2] - lo_z) - 92.0).abs() < 1e-2,
        "height {}",
        hi[2] - lo_z
    );

    // Weapon basis self-check yields unity barrel dot.
    let raw_rig = Rig::new(&character.mesh);
    let wb = solve_weapon_and_akimbo_basis(&raw_rig, idle, &raw_rig, idle).expect("weapon basis");
    assert!((wb.barrel_dot_before - 1.0).abs() < 1e-4);
    assert!((wb.barrel_dot_after - 1.0).abs() < 1e-4);

    // Enforce quat continuity eliminates all flips.
    let loops = default_loop_sequences();
    enforce_quat_continuity_and_seams(&mut character.animations, &loops, false);
    let after = audit_quat_continuity(&character.animations, &loops);
    assert_eq!(after.flips_found, 0);

    // Self-verification against itself passes cleanly.
    let report = verify_character_against_stock(
        &character.name,
        &raw_rig,
        &character.animations,
        &character.name,
        &raw_rig,
        &character.animations,
        &VerifyThresholds::default(),
    );
    assert_eq!(report.overall, CheckStatus::Pass, "{report:#?}");
}

#[test]
fn real_uc2_k_female_ports_with_head_merge_skins_and_exact_calibration() {
    let Some(ukx_path) =
        unrealizer_core::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), "K_Female.ukx")
    else {
        return;
    };
    let Some(skins_path) = unrealizer_core::test_support::test_asset(
        env!("CARGO_MANIFEST_DIR"),
        "T_CharacterSkins.utx",
    ) else {
        return;
    };

    let bundle = unrealizer_core::ut2004_port::load_uc2_source(
        &ukx_path,
        Some("lauren_body"),
        None,
        false,
        &[skins_path],
    )
    .expect("load_uc2_source");

    assert_eq!(bundle.game, unrealizer_core::ut2004_port::SourceGame::Uc2);
    // Body + auto-paired lauren_head merged onto >=2 raw slots (compacted to Body=0, Head=1 in .uc).
    assert!(bundle.closure.character.mesh.materials.len() >= 2);
    assert!(
        bundle
            .closure
            .textures
            .iter()
            .filter(|t| t.is_some())
            .count()
            >= 2,
        "both Body and Head textures should resolve from T_CharacterSkins.utx"
    );
    assert!(
        bundle
            .attach_tags
            .iter()
            .any(|t| t.tag.eq_ignore_ascii_case("bip01 l hand")),
        "expected UC2 akimbo left-hand ATTACHNAME tag: {:?}",
        bundle.attach_tags
    );

    let mut opts = unrealizer_core::ut2004_port::PortOptions::new("LaurenUC2Test");
    opts.target_height_override = Some(92.0);
    opts.target_floor_override = Some(-44.95);

    let out = unrealizer_core::ut2004_port::port_bundle_to_ut2004(bundle, &opts)
        .expect("port_bundle_to_ut2004");

    assert!((out.summary.scale_floor.measured_floor_z - (-44.95)).abs() < 1e-2);
    let q = out.summary.quat_audit.as_ref().expect("quat_audit");
    assert!(
        q.sequences_checked >= 200,
        "got {} seqs",
        q.sequences_checked
    );
    assert!(
        out.summary.upl_audit.is_clean(),
        "{:?}",
        out.summary.upl_audit
    );

    // Verify all expected UT2004 build files were generated.
    assert!(out.files.contains_key(std::path::Path::new(
        "LaurenUC2Test/Models/LaurenUC2Test.psk"
    )));
    assert!(out.files.contains_key(std::path::Path::new(
        "LaurenUC2Test/Models/LaurenUC2Test.psa"
    )));
    assert!(out
        .files
        .contains_key(std::path::Path::new("System/LaurenUC2Test.upl")));
    assert!(out
        .files
        .contains_key(std::path::Path::new("port_report.json")));

    let uc = String::from_utf8_lossy(
        out.files
            .get(std::path::Path::new(
                "LaurenUC2Test/Classes/LaurenUC2Test.uc",
            ))
            .expect("generated .uc"),
    );
    assert!(
        uc.contains("#exec MESH ORIGIN"),
        "missing calibrated MESH ORIGIN in:\n{uc}"
    );
    assert!(
        uc.contains("#exec MESH SCALE"),
        "missing calibrated MESH SCALE in:\n{uc}"
    );
    assert!(
        uc.contains("TAG=\"bip01 l hand\""),
        "missing UC2 akimbo ATTACHNAME in:\n{uc}"
    );
}

#[test]
fn real_unreal2_aida_gem_ports_with_calibration_and_smoothing() {
    let Some(gem_path) =
        unrealizer_core::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), "Aida.gem")
    else {
        return;
    };

    let bundle = unrealizer_core::ut2004_port::load_unreal2_source(&gem_path, Some("Aida"), &[])
        .expect("load_unreal2_source");
    assert_eq!(
        bundle.game,
        unrealizer_core::ut2004_port::SourceGame::Unreal2
    );
    assert!(!bundle.closure.character.mesh.vertices.is_empty());
    assert!(!bundle.closure.character.animations.is_empty());

    let mut opts = unrealizer_core::ut2004_port::PortOptions::new("AidaU2Test");
    opts.target_height_override = Some(92.0);
    opts.target_floor_override = Some(-46.39);

    let out =
        unrealizer_core::ut2004_port::port_bundle_to_ut2004(bundle, &opts).expect("port Aida.gem");
    assert!((out.summary.scale_floor.measured_floor_z - (-46.39)).abs() < 1e-2);
    assert!(out.summary.upl_audit.menu_lock_errors.is_empty());
    assert!(out.summary.upl_audit.duplicate_names.is_empty());
    assert!(out
        .files
        .contains_key(std::path::Path::new("AidaU2Test/Models/AidaU2Test.psk")));
    assert!(out
        .files
        .contains_key(std::path::Path::new("AidaU2Test/Models/AidaU2Test.psa")));
}

#[test]
fn real_unreal2_aida_with_stock_ref_emits_righthand_attachname() {
    let Some(gem_path) =
        unrealizer_core::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), "Aida.gem")
    else {
        return;
    };
    let Some(stock_ukx) =
        unrealizer_core::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), "HumanFemaleA.ukx")
    else {
        return;
    };
    let tmp = std::env::temp_dir().join(format!(
        "unrealizer_ut2004_righthand_{}",
        std::process::id()
    ));
    let anims_dir = tmp.join("Animations");
    std::fs::create_dir_all(&anims_dir).expect("create temp Animations dir");
    let link_ukx = anims_dir.join("HumanFemaleA.ukx");
    let _ = std::fs::remove_file(&link_ukx);
    std::fs::copy(&stock_ukx, &link_ukx).expect("copy stock HumanFemaleA.ukx");

    let bundle = unrealizer_core::ut2004_port::load_unreal2_source(&gem_path, Some("Aida"), &[])
        .expect("load_unreal2_source");
    let mut opts = unrealizer_core::ut2004_port::PortOptions::new("AidaSocketTest");
    opts.ut2004_root = Some(tmp.clone());

    let out = unrealizer_core::ut2004_port::port_bundle_to_ut2004(bundle, &opts)
        .expect("port Aida with stock ref");
    let _ = std::fs::remove_dir_all(&tmp);

    let uc = String::from_utf8_lossy(
        out.files
            .get(std::path::Path::new(
                "AidaSocketTest/Classes/AidaSocketTest.uc",
            ))
            .expect("generated .uc"),
    );
    assert!(
        uc.contains("#exec MESH ATTACHNAME")
            && uc.contains("BONE=\"ut_righthand\"")
            && uc.contains("TAG=\"righthand\""),
        "expected calibrated righthand ATTACHNAME on Unreal 2 rig in:\n{uc}"
    );
}

#[test]
fn real_ut3_krall_upk_ports_with_ut2004_alias_bones_and_exact_scale() {
    let Some(upk_path) =
        unrealizer_core::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), "CH_Krall_Cine.upk")
    else {
        return;
    };

    let bundle = unrealizer_core::ut2004_port::load_ut3_source(&upk_path, None, &[])
        .expect("load_ut3_source");
    assert_eq!(bundle.game, unrealizer_core::ut2004_port::SourceGame::Ut3);
    assert!(
        bundle
            .closure
            .character
            .skeleton
            .bones
            .iter()
            .any(|b| b.name.eq_ignore_ascii_case("Bip01 Head")),
        "expected UT2004 alias leaf bone Bip01 Head on UT3 Krall"
    );

    let mut opts = unrealizer_core::ut2004_port::PortOptions::new("KrallUT3Test");
    opts.target_height_override = Some(93.8);
    opts.target_floor_override = Some(-45.62);

    let out = unrealizer_core::ut2004_port::port_bundle_to_ut2004(bundle, &opts)
        .expect("port CH_Krall_Cine.upk");
    assert!((out.summary.scale_floor.measured_floor_z - (-45.62)).abs() < 1e-2);
    assert!(out.summary.upl_audit.menu_lock_errors.is_empty());
    assert!(out.summary.upl_audit.duplicate_names.is_empty());
    assert!(out
        .files
        .contains_key(std::path::Path::new("KrallUT3Test/Models/KrallUT3Test.psk")));
}

#[test]
fn real_ut99_upak_marine_auto_rigs_and_calibrates_onto_ut2004_biped() {
    let Some(upak_path) =
        unrealizer_core::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), "ue1/UPak.u")
    else {
        return;
    };

    let bundle =
        unrealizer_core::ut2004_port::load_ut99_source(&upak_path, Some("marine"), &[], None)
            .expect("load_ut99_source");
    assert_eq!(bundle.game, unrealizer_core::ut2004_port::SourceGame::Ut99);
    assert!(!bundle.closure.character.mesh.vertices.is_empty());
    assert!(
        bundle
            .closure
            .character
            .mesh
            .vertices
            .iter()
            .all(|v| !v.influences.is_empty()),
        "every UT99 vertex must be skinned onto the donor UT2004 skeleton"
    );

    let mut opts = unrealizer_core::ut2004_port::PortOptions::new("MarineUT99Test");
    opts.target_height_override = Some(88.67);
    opts.target_floor_override = Some(-44.95);

    let out = unrealizer_core::ut2004_port::port_bundle_to_ut2004(bundle, &opts)
        .expect("port UPak.u marine");
    assert!((out.summary.scale_floor.measured_floor_z - (-44.95)).abs() < 1e-2);
    assert!(out.summary.upl_audit.menu_lock_errors.is_empty());
    assert!(out.files.contains_key(std::path::Path::new(
        "MarineUT99Test/Models/MarineUT99Test.psk"
    )));
}
