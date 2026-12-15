// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! 5-Engine Cross-Engine Precision Porting Pilot Benchmark (UE1, UE2, UE3, UE4, UE5).
//!
//! Runs the unified `ut2004_port::precision` pipeline on one real local character
//! per Unreal Engine generation against `HumanFemaleA.ukx` (`MercFemaleA`),
//! printing a full quantitative gate table and optionally exporting `.glb` files
//! to `UNREALIZER_PILOT_EXPORT_DIR` for visual proof renders.

use std::path::PathBuf;

use unrealizer_core::assets::ue2;
use unrealizer_core::convert::precision_retarget::{
    detect_convention, eval_world_frame_transforms, evaluate_precision_port, PrecisionPortReport,
    SkeletonConvention,
};
use unrealizer_core::ir::IrCharacter;
use unrealizer_core::package::Package;
use unrealizer_core::test_support::test_asset;
use unrealizer_core::ut2004_port::precision::{
    load_precision_source, normalize_to_pawn_space, port_character_precision, PrecisionPortConfig,
    PrecisionPortMode, PrecisionSourceEngine,
};
use unrealizer_core::ut2004_port::{
    load_uc2_source, load_ut3_source, load_ut99_source, port_bundle_to_ut2004,
    verify_character_against_stock, CheckStatus, PortOptions, PortVerifyReport, Rig,
    VerifyThresholds,
};

struct PilotSpec {
    slug: &'static str,
    engine: PrecisionSourceEngine,
    rel_path: &'static str,
    mesh_name: Option<&'static str>,
}

const PILOT_CASES: &[PilotSpec] = &[
    PilotSpec {
        slug: "ue1",
        engine: PrecisionSourceEngine::Ue1,
        rel_path: "ue1/UPak.u",
        mesh_name: Some("marine"),
    },
    PilotSpec {
        slug: "ue2",
        engine: PrecisionSourceEngine::Ue2,
        rel_path: "K_Female.ukx",
        mesh_name: Some("lauren_body"),
    },
    PilotSpec {
        slug: "ue3",
        engine: PrecisionSourceEngine::Ue3,
        rel_path: "CH_Krall_Cine.upk",
        mesh_name: None,
    },
    PilotSpec {
        slug: "ue4",
        engine: PrecisionSourceEngine::Ue4,
        rel_path: "ue4/cooked/CodeVein/SK_Inner_Female1.uasset",
        mesh_name: None,
    },
    PilotSpec {
        slug: "ue5",
        engine: PrecisionSourceEngine::Ue5,
        rel_path: "ue5/female_common.uasset",
        mesh_name: None,
    },
];

fn mode_label(mode: PrecisionPortMode) -> &'static str {
    match mode {
        PrecisionPortMode::Auto => "Auto",
        PrecisionPortMode::RebindToTarget => "B1:Rebind",
        PrecisionPortMode::PreserveSourceRig => "B2:Preserve",
    }
}

#[test]
fn five_engine_precision_port_pilot() {
    let Some(stock_path) = test_asset(env!("CARGO_MANIFEST_DIR"), "HumanFemaleA.ukx") else {
        return;
    };
    let stock_bytes = std::fs::read(&stock_path).expect("read HumanFemaleA.ukx");
    let stock_pkg = Package::parse(&stock_bytes).expect("parse HumanFemaleA.ukx");
    let stock_raw = ue2::read_character_named(&stock_pkg, &stock_bytes, Some("MercFemaleA"))
        .expect("read MercFemaleA");
    let stock_norm = normalize_to_pawn_space(&stock_raw);
    let stock_rig = Rig::new(&stock_norm.mesh);

    let stock_slots: Vec<_> = stock_norm
        .animations
        .iter()
        .filter(|a| matches!(a.name.as_str(), "Idle_Rifle" | "RunF" | "Vehicle_Driving"))
        .cloned()
        .collect();
    let stock_rep = evaluate_precision_port(
        &stock_norm.mesh,
        SkeletonConvention::LegacyUnreal,
        &stock_slots,
        None,
    );
    eprintln!(
        "[STOCK] MercFemaleA ({} verts, {} bones): bind_flips={} bind_stretch={:.4} anim_p99_stretch={:.4} anim_flipped_area={:.4}% max_stretch={:.3} raw_flips={} seam_tear={:.6} xlimb={} qflips={} loop_seam={:.2}° passed={}",
        stock_norm.mesh.vertices.len(),
        stock_norm.skeleton.bones.len(),
        stock_rep.bind_flip_count,
        stock_rep.bind_max_edge_stretch,
        stock_rep.anim_p99_edge_stretch,
        stock_rep.anim_flipped_area_ratio * 100.0,
        stock_rep.max_edge_stretch,
        stock_rep.flip_count,
        stock_rep.seam_tear_max_uu,
        stock_rep.cross_limb_violations,
        stock_rep.quat_flips,
        stock_rep.max_loop_seam_deg,
        stock_rep.passed
    );

    let export_dir = std::env::var_os("UNREALIZER_PILOT_EXPORT_DIR").map(PathBuf::from);
    if let Some(ref dir) = export_dir {
        std::fs::create_dir_all(dir).expect("create UNREALIZER_PILOT_EXPORT_DIR");
    }

    let mut rows = Vec::new();
    rows.push(format!(
        "| Stock UT2004 | MercFemaleA | Baseline | 1.0000 | 0 | {} | {:.4} | {:.4}% | {:.3} | {} | {:.6} | {} | {:.4} | {} |",
        stock_rep.bind_flip_count,
        stock_rep.anim_p99_edge_stretch,
        stock_rep.anim_flipped_area_ratio * 100.0,
        stock_rep.max_edge_stretch,
        stock_rep.flip_count,
        stock_rep.seam_tear_max_uu,
        stock_rep.cross_limb_violations,
        stock_rep.barrel_dot.unwrap_or(1.0),
        stock_rep.passed
    ));
    let mut failures = Vec::new();
    if !stock_rep.passed {
        failures.push(format!(
            "Stock (MercFemaleA): precision gate failed: {:?}",
            stock_rep.notes
        ));
    }
    let mut ran = 0usize;

    for spec in PILOT_CASES {
        let Some(src_path) = test_asset(env!("CARGO_MANIFEST_DIR"), spec.rel_path) else {
            eprintln!("skipping {} ({} not present)", spec.slug, spec.rel_path);
            continue;
        };
        ran += 1;

        let source = load_precision_source(spec.engine, &src_path, spec.mesh_name)
            .unwrap_or_else(|e| panic!("load {} ({}): {e}", spec.engine, spec.rel_path));

        let export_glb_path = export_dir
            .as_ref()
            .map(|dir| dir.join(format!("{}.glb", spec.slug)));

        let config = PrecisionPortConfig {
            mode: PrecisionPortMode::Auto,
            max_influences: 4,
            distribute_twist_ratio: 0.5,
            retarget_slots: vec![
                "Idle_Rifle".to_string(),
                "RunF".to_string(),
                "Vehicle_Driving".to_string(),
            ],
            export_glb_path: export_glb_path.clone(),
        };

        let out = port_character_precision(&source, spec.engine, &stock_raw, &config)
            .unwrap_or_else(|e| panic!("port {} ({}): {e}", spec.engine, source.name));

        if let Some(ref glb) = export_glb_path {
            let bytes = std::fs::read(glb).expect("read exported glb");
            assert!(
                bytes.len() > 12 && bytes.starts_with(b"glTF"),
                "{}: invalid GLB binary header",
                glb.display()
            );
        }

        let bind_rep = evaluate_precision_port(
            &out.character.mesh,
            SkeletonConvention::LegacyUnreal,
            &[],
            None,
        );
        let out_rig = Rig::new(&out.character.mesh);
        let verify_rep = verify_character_against_stock(
            &out.source_name,
            &out_rig,
            &out.character.animations,
            &stock_norm.name,
            &stock_rig,
            &stock_norm.animations,
            &VerifyThresholds::default(),
        );
        let check_str = |name: &str| -> String {
            verify_rep
                .checks
                .iter()
                .find(|c| c.name == name)
                .map(|c| format!("{:?}:{}", c.status, c.summary))
                .unwrap_or_default()
        };

        eprintln!(
            "[{}] {} ({} verts, {} -> {} bones): bind_gate=[passed={} stretch={:.3} flips={} xlimb={}] scale=[{}] ground=[{}] weapon=[{}] vehicle=[{}]",
            out.engine,
            out.source_name,
            source.mesh.vertices.len(),
            source.skeleton.bones.len(),
            out.character.skeleton.bones.len(),
            bind_rep.passed,
            bind_rep.max_edge_stretch,
            bind_rep.flip_count,
            bind_rep.cross_limb_violations,
            check_str("scale"),
            check_str("ground"),
            check_str("weapons"),
            check_str("vehicles"),
        );

        let bdot_str = out
            .report
            .barrel_dot
            .map_or_else(|| "None".to_string(), |d| format!("{d:.4}"));
        rows.push(format!(
            "| {} | {} | {} | {:.4} | {} | {} | {:.4} | {:.4}% | {:.3} | {} | {:.6} | {} | {} | {} |",
            out.engine,
            out.source_name,
            mode_label(out.mode_used),
            out.scale_applied,
            out.folded_bones,
            out.report.bind_flip_count,
            out.report.anim_p99_edge_stretch,
            out.report.anim_flipped_area_ratio * 100.0,
            out.report.max_edge_stretch,
            out.report.flip_count,
            out.report.seam_tear_max_uu,
            out.report.cross_limb_violations,
            bdot_str,
            out.report.passed
        ));

        if !bind_rep.passed {
            failures.push(format!(
                "{} ({}): bind-pose gate failed: {:?}",
                out.engine, out.source_name, bind_rep.notes
            ));
        }
        if !out.report.passed {
            failures.push(format!(
                "{} ({}): precision gate failed: {:?}",
                out.engine, out.source_name, out.report.notes
            ));
        }
        if out.report.seam_tear_max_uu > 1e-4 {
            failures.push(format!(
                "{} ({}): seam_tear_max_uu {:.6} > 1e-4",
                out.engine, out.source_name, out.report.seam_tear_max_uu
            ));
        }
        if out.report.cross_limb_violations != 0 {
            failures.push(format!(
                "{} ({}): cross_limb_violations {} != 0",
                out.engine, out.source_name, out.report.cross_limb_violations
            ));
        }
        if out.report.quat_flips != 0 {
            failures.push(format!(
                "{} ({}): quat_flips {} != 0",
                out.engine, out.source_name, out.report.quat_flips
            ));
        }
        if !out.weapon_grip_solved {
            failures.push(format!(
                "{} ({}): weapon_grip_solved == false",
                out.engine, out.source_name
            ));
        }
        if out.report.barrel_dot.is_none_or(|d| d < 0.90) {
            failures.push(format!(
                "{} ({}): barrel_dot {:?} < 0.90",
                out.engine, out.source_name, out.report.barrel_dot
            ));
        }
        if verify_rep
            .checks
            .iter()
            .any(|c| matches!(c.name.as_str(), "scale" | "ground") && c.status == CheckStatus::Fail)
        {
            failures.push(format!(
                "{} ({}): verify.rs scale/ground check failed: {verify_rep:#?}",
                out.engine, out.source_name
            ));
        }
    }

    println!();
    println!("| Engine | Character | Mode | Scale | Folded Bones | Bind Flips | Anim P99 Stretch | Anim Flipped Area % | Max Stretch | Raw Flips | Seam Tear | Cross-Limb | Barrel Dot | Passed |");
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for r in &rows {
        println!("{r}");
    }
    println!();

    assert!(
        stock_rep.passed,
        "stock MercFemaleA failed precision gate: {:?}",
        stock_rep.notes
    );
    if ran == 0 {
        eprintln!("skipping 5-engine assertions: no local pilot source assets present");
        return;
    }
    assert!(
        failures.is_empty(),
        "5-engine pilot gate failures:\n{}",
        failures.join("\n")
    );
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn with_temp_ut2004_root<F: FnOnce(PathBuf)>(f: F) {
    let Some(stock_ukx) = test_asset(env!("CARGO_MANIFEST_DIR"), "HumanFemaleA.ukx") else {
        return;
    };
    let tmp = std::env::temp_dir().join(format!("unrealizer_head_to_head_{}", std::process::id()));
    let anims = tmp.join("Animations");
    std::fs::create_dir_all(&anims).expect("create temp Animations");
    let dst = anims.join("HumanFemaleA.ukx");
    let _ = std::fs::remove_file(&dst);
    std::fs::copy(&stock_ukx, &dst).expect("copy HumanFemaleA");
    let _guard = TempDirGuard(tmp.clone());
    f(tmp);
}

fn compute_stock_barrel_dir(stock_norm: &IrCharacter) -> [f32; 3] {
    let idle = stock_norm
        .animations
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("Idle_Rifle"))
        .or_else(|| {
            stock_norm
                .animations
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("Idle_Rest"))
        })
        .or_else(|| stock_norm.animations.first());
    let Some(seq) = idle else {
        return [1.0, 0.0, 0.0];
    };
    let pose_g = eval_world_frame_transforms(
        &stock_norm.skeleton,
        seq,
        0,
        SkeletonConvention::LegacyUnreal,
    );
    const CANDIDATES: &[&str] = &[
        "Bone_weapon",
        "ut_righthand",
        "b_RightWeapon",
        "weaponbone",
        "weapon",
    ];
    let wb_idx = CANDIDATES.iter().find_map(|cand| {
        stock_norm
            .mesh
            .skeleton
            .bones
            .iter()
            .position(|b| b.name.eq_ignore_ascii_case(cand))
    });
    let Some(wb) = wb_idx.and_then(|i| pose_g.get(i)) else {
        return [1.0, 0.0, 0.0];
    };
    let r = &wb.0;
    let v = [r[0][0], r[1][0], r[2][0]];
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 1e-6 {
        [v[0] / len, v[1] / len, v[2] / len]
    } else {
        [1.0, 0.0, 0.0]
    }
}

fn filter_eval_slots(ch: &mut IrCharacter) {
    ch.animations.retain(|a| {
        a.name.eq_ignore_ascii_case("Idle_Rifle")
            || a.name.eq_ignore_ascii_case("RunF")
            || a.name.eq_ignore_ascii_case("Vehicle_Driving")
    });
}

struct EvalPair {
    prec: PrecisionPortReport,
    verify: PortVerifyReport,
}

fn eval_apples_to_apples(
    label: &str,
    ch: &IrCharacter,
    stock_norm: &IrCharacter,
    stock_rig: &Rig<'_>,
    stock_barrel_dir: [f32; 3],
) -> EvalPair {
    let prec = evaluate_precision_port(
        &ch.mesh,
        SkeletonConvention::LegacyUnreal,
        &ch.animations,
        Some(stock_barrel_dir),
    );
    let rig = Rig::new(&ch.mesh);
    let verify = verify_character_against_stock(
        label,
        &rig,
        &ch.animations,
        &stock_norm.name,
        stock_rig,
        &stock_norm.animations,
        &VerifyThresholds::default(),
    );
    EvalPair { prec, verify }
}

fn format_status(s: CheckStatus) -> &'static str {
    match s {
        CheckStatus::Pass => "Pass",
        CheckStatus::Warn => "Warn",
        CheckStatus::Fail => "Fail",
        CheckStatus::Skip => "Skip",
    }
}

fn format_verify_scale(rep: &PortVerifyReport) -> String {
    let Some(c) = rep.checks.iter().find(|c| c.name == "scale") else {
        return "N/A".to_string();
    };
    let pct = c.details.get("delta_pct").and_then(|v| v.as_f64());
    match pct {
        Some(p) => format!("{} ({p:+.1}%)", format_status(c.status)),
        None => format_status(c.status).to_string(),
    }
}

fn format_verify_ground(rep: &PortVerifyReport) -> String {
    let Some(c) = rep.checks.iter().find(|c| c.name == "ground") else {
        return "N/A".to_string();
    };
    let idle = c
        .details
        .get("idle_floor_delta_uu")
        .and_then(|v| v.as_f64());
    let mv = c
        .details
        .get("worst_move_delta_uu")
        .and_then(|v| v.as_f64());
    match (idle, mv) {
        (Some(i), Some(m)) => format!("{} (idle {i:.2} / move {m:.2} UU)", format_status(c.status)),
        _ => format_status(c.status).to_string(),
    }
}

fn format_verify_weapons(rep: &PortVerifyReport) -> String {
    let Some(c) = rep.checks.iter().find(|c| c.name == "weapons") else {
        return "N/A".to_string();
    };
    let pos = c
        .details
        .get("rhand_delta_frac_height")
        .and_then(|v| v.as_f64())
        .map(|f| format!("{:.1}%H", f * 100.0))
        .unwrap_or_else(|| "None".to_string());
    let bdot = c
        .details
        .get("barrel_dot")
        .and_then(|v| v.as_f64())
        .map(|d| format!("{d:.3}"))
        .unwrap_or_else(|| "None".to_string());
    format!("{} ({pos} / dot {bdot})", format_status(c.status))
}

fn format_verify_vehicles(rep: &PortVerifyReport) -> String {
    let Some(c) = rep.checks.iter().find(|c| c.name == "vehicles") else {
        return "N/A".to_string();
    };
    let mean = c
        .details
        .get("mean_delta_frac_height")
        .and_then(|v| v.as_f64())
        .map(|f| format!("{:.1}%H", f * 100.0))
        .unwrap_or_else(|| "None".to_string());
    format!("{} ({mean})", format_status(c.status))
}

#[test]
fn head_to_head_vs_existing_port_pipeline() {
    let Some(stock_path) = test_asset(env!("CARGO_MANIFEST_DIR"), "HumanFemaleA.ukx") else {
        return;
    };
    let stock_bytes = std::fs::read(&stock_path).expect("read HumanFemaleA.ukx");
    let stock_pkg = Package::parse(&stock_bytes).expect("parse HumanFemaleA.ukx");
    let stock_raw = ue2::read_character_named(&stock_pkg, &stock_bytes, Some("MercFemaleA"))
        .expect("read MercFemaleA");
    let stock_norm = normalize_to_pawn_space(&stock_raw);
    let stock_rig = Rig::new(&stock_norm.mesh);
    let stock_barrel_dir = compute_stock_barrel_dir(&stock_norm);

    let precision_cfg = PrecisionPortConfig {
        mode: PrecisionPortMode::Auto,
        max_influences: 4,
        distribute_twist_ratio: 0.5,
        retarget_slots: vec![
            "Idle_Rifle".to_string(),
            "RunF".to_string(),
            "Vehicle_Driving".to_string(),
        ],
        export_glb_path: None,
    };

    struct CaseResult {
        label: &'static str,
        old: EvalPair,
        new: EvalPair,
    }
    let mut results: Vec<CaseResult> = Vec::new();

    with_temp_ut2004_root(|ut2004_root| {
        // 1. UE1: test-assets/ue1/UPak.u (`marine`)
        if let Some(upak) = test_asset(env!("CARGO_MANIFEST_DIR"), "ue1/UPak.u") {
            let bundle = load_ut99_source(&upak, Some("marine"), &[], Some(&ut2004_root))
                .expect("old load UPak marine");
            let mut opts = PortOptions::new("HeadMarine");
            opts.ut2004_root = Some(ut2004_root.clone());
            let old_out = port_bundle_to_ut2004(bundle, &opts).expect("old port UPak marine");
            let mut old_char = old_out.character;
            filter_eval_slots(&mut old_char);
            let old_norm = normalize_to_pawn_space(&old_char);
            let old_conv = detect_convention(&old_norm.mesh, &old_norm.skeleton);
            eprintln!(
                "[HEAD-TO-HEAD] UE1 Old normalized conv={old_conv:?} anims={:?}",
                old_norm
                    .animations
                    .iter()
                    .map(|a| &a.name)
                    .collect::<Vec<_>>()
            );
            let old_eval = eval_apples_to_apples(
                "UE1-Old",
                &old_norm,
                &stock_norm,
                &stock_rig,
                stock_barrel_dir,
            );

            let new_src = load_precision_source(PrecisionSourceEngine::Ue1, &upak, Some("marine"))
                .expect("new load UPak marine");
            let new_out = port_character_precision(
                &new_src,
                PrecisionSourceEngine::Ue1,
                &stock_raw,
                &precision_cfg,
            )
            .expect("new port UPak marine");
            let new_eval = eval_apples_to_apples(
                "UE1-New",
                &new_out.character,
                &stock_norm,
                &stock_rig,
                stock_barrel_dir,
            );

            results.push(CaseResult {
                label: "UE1 (marine)",
                old: old_eval,
                new: new_eval,
            });
        }

        // 2. UE2: test-assets/K_Female.ukx (`lauren_body`) + test-assets/T_CharacterSkins.utx
        if let (Some(ukx), Some(skins)) = (
            test_asset(env!("CARGO_MANIFEST_DIR"), "K_Female.ukx"),
            test_asset(env!("CARGO_MANIFEST_DIR"), "T_CharacterSkins.utx"),
        ) {
            let bundle = load_uc2_source(&ukx, Some("lauren_body"), None, false, &[skins])
                .expect("old load K_Female");
            let mut opts = PortOptions::new("HeadLauren");
            opts.ut2004_root = Some(ut2004_root.clone());
            let old_out = port_bundle_to_ut2004(bundle, &opts).expect("old port K_Female");
            let mut old_char = old_out.character;
            filter_eval_slots(&mut old_char);
            let old_norm = normalize_to_pawn_space(&old_char);
            let old_conv = detect_convention(&old_norm.mesh, &old_norm.skeleton);
            eprintln!(
                "[HEAD-TO-HEAD] UE2 Old normalized conv={old_conv:?} anims={:?}",
                old_norm
                    .animations
                    .iter()
                    .map(|a| &a.name)
                    .collect::<Vec<_>>()
            );
            let old_eval = eval_apples_to_apples(
                "UE2-Old",
                &old_norm,
                &stock_norm,
                &stock_rig,
                stock_barrel_dir,
            );

            let new_src =
                load_precision_source(PrecisionSourceEngine::Ue2, &ukx, Some("lauren_body"))
                    .expect("new load K_Female");
            let new_out = port_character_precision(
                &new_src,
                PrecisionSourceEngine::Ue2,
                &stock_raw,
                &precision_cfg,
            )
            .expect("new port K_Female");
            let new_eval = eval_apples_to_apples(
                "UE2-New",
                &new_out.character,
                &stock_norm,
                &stock_rig,
                stock_barrel_dir,
            );

            results.push(CaseResult {
                label: "UE2 (lauren_body)",
                old: old_eval,
                new: new_eval,
            });
        }

        // 3. UE3: test-assets/CH_Krall_Cine.upk
        if let Some(upk) = test_asset(env!("CARGO_MANIFEST_DIR"), "CH_Krall_Cine.upk") {
            let bundle = load_ut3_source(&upk, None, &[]).expect("old load CH_Krall_Cine");
            let mut opts = PortOptions::new("HeadKrall");
            opts.ut2004_root = Some(ut2004_root.clone());
            let old_out = port_bundle_to_ut2004(bundle, &opts).expect("old port CH_Krall_Cine");
            let mut old_char = old_out.character;
            filter_eval_slots(&mut old_char);
            let old_norm = normalize_to_pawn_space(&old_char);
            let old_conv = detect_convention(&old_norm.mesh, &old_norm.skeleton);
            eprintln!(
                "[HEAD-TO-HEAD] UE3 Old normalized conv={old_conv:?} anims={:?}",
                old_norm
                    .animations
                    .iter()
                    .map(|a| &a.name)
                    .collect::<Vec<_>>()
            );
            let old_eval = eval_apples_to_apples(
                "UE3-Old",
                &old_norm,
                &stock_norm,
                &stock_rig,
                stock_barrel_dir,
            );

            let new_src = load_precision_source(PrecisionSourceEngine::Ue3, &upk, None)
                .expect("new load CH_Krall_Cine");
            let new_out = port_character_precision(
                &new_src,
                PrecisionSourceEngine::Ue3,
                &stock_raw,
                &precision_cfg,
            )
            .expect("new port CH_Krall_Cine");
            let new_eval = eval_apples_to_apples(
                "UE3-New",
                &new_out.character,
                &stock_norm,
                &stock_rig,
                stock_barrel_dir,
            );

            results.push(CaseResult {
                label: "UE3 (CH_Krall_Cine)",
                old: old_eval,
                new: new_eval,
            });
        }
    });

    assert!(
        !results.is_empty(),
        "expected at least 1 character in head-to-head benchmark"
    );

    println!();
    print!("| Metric |");
    for r in &results {
        print!(
            " {} Old (`port_bundle_to_ut2004`) | {} New (`precision`) |",
            r.label, r.label
        );
    }
    println!();
    print!("|---|");
    for _ in &results {
        print!("---|---|");
    }
    println!();

    let print_row = |metric: &str, f: &dyn Fn(&EvalPair) -> String| {
        print!("| {metric} |");
        for r in &results {
            print!(" {} | {} |", f(&r.old), f(&r.new));
        }
        println!();
    };

    print_row("seam_tear_max_uu", &|e| {
        format!("{:.6}", e.prec.seam_tear_max_uu)
    });
    print_row("cross_limb_violations", &|e| {
        format!("{}", e.prec.cross_limb_violations)
    });
    print_row("bind_flip_count", &|e| {
        format!("{}", e.prec.bind_flip_count)
    });
    print_row("anim_p99_edge_stretch", &|e| {
        format!("{:.4}", e.prec.anim_p99_edge_stretch)
    });
    print_row("anim_flipped_area_ratio", &|e| {
        format!("{:.4}%", e.prec.anim_flipped_area_ratio * 100.0)
    });
    print_row("quat_flips", &|e| format!("{}", e.prec.quat_flips));
    print_row("max_loop_seam_deg", &|e| {
        format!("{:.2}°", e.prec.max_loop_seam_deg)
    });
    print_row("barrel_dot (precision)", &|e| {
        e.prec
            .barrel_dot
            .map_or_else(|| "None".to_string(), |d| format!("{d:.4}"))
    });
    print_row("precision passed", &|e| format!("{}", e.prec.passed));
    print_row("verify scale", &|e| format_verify_scale(&e.verify));
    print_row("verify ground", &|e| format_verify_ground(&e.verify));
    print_row("verify weapons (pos %H / barrel_dot)", &|e| {
        format_verify_weapons(&e.verify)
    });
    print_row("verify vehicles (mean %H)", &|e| {
        format_verify_vehicles(&e.verify)
    });
    println!();
}
