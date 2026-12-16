// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

use std::path::{Path, PathBuf};

use unrealizer_core::assets::psk::inspect_psa;
use unrealizer_core::ut2004_port::{
    golem_bake, load_unreal2_source, port_bundle_to_ut2004, PortOptions, PortOutput,
};

fn unreal2_root() -> Option<PathBuf> {
    unrealizer_core::games::default_steam_roots(&std::env::home_dir()?)
        .into_iter()
        .map(|root| root.join("steamapps/common/Unreal II The Awakening"))
        .find(|root| root.is_dir())
}

fn check_yaw(source: &Path, options: &PortOptions, baked: &PortOutput) {
    if options.ut2004_root.is_some() {
        let bundle = load_unreal2_source(source, None, &[]).unwrap();
        let normal = port_bundle_to_ut2004(bundle, options).unwrap();
        assert_eq!(normal.summary.scale_floor.rotation, [0, -16384, 0]);
        assert_eq!(
            baked.summary.scale_floor.rotation,
            normal.summary.scale_floor.rotation
        );
    }
}

fn check_land_starts(report: &serde_json::Value) {
    for (suffix, dir, start) in [
        ("B", "Back", 4),
        ("F", "Frwd", 5),
        ("L", "Left", 5),
        ("R", "Rght", 5),
    ] {
        let land = &report["slots"][format!("Jump{suffix}_Land")];
        assert_eq!(land["source_clip"], format!("Land{dir}01_SS"));
        assert_eq!(land["start_frame"], start);
    }
    assert_eq!(report["slots"]["Jump_Land"]["start_frame"], 0);
}

#[test]
fn aida_and_skaarj_clocks_landing_strafes_and_yaw_if_installed() {
    let Some(root) = unreal2_root() else { return };
    for (name, fps) in [("Aida", 34.5), ("SkaarjLight", 30.)] {
        let source = root.join(format!("Meshes/Characters/{name}/{name}.gem"));
        if !source.is_file() {
            continue;
        }
        let mut options = PortOptions::new(name);
        let stock = root.with_file_name("Unreal Tournament 2004");
        options.ut2004_root = stock.is_dir().then_some(stock);
        let output = golem_bake::port(&source, None, &[], options.clone()).unwrap();
        check_yaw(&source, &options, &output);
        let report: serde_json::Value =
            serde_json::from_slice(&output.files[Path::new(&format!("{name}.bake_report.json"))])
                .unwrap();
        assert_eq!(report["slots"]["RunF"]["rate"], fps);
        if name == "SkaarjLight" {
            check_land_starts(&report);
            for slot in ["CrouchL", "CrouchR"] {
                let info = &report["slots"][slot];
                assert_eq!(info["agent_action"], "A_D_WalkFrwd");
                assert!(info["reason"].as_str().unwrap().contains("both strafes"));
            }
        }
    }
}

#[test]
fn marine_medium_agent_bake_if_installed() {
    let Some(root) = unreal2_root() else { return };
    let source = root.join("Meshes/Characters/MarineMedium/MarineMediumBody.gem");
    if !source.is_file() {
        return;
    }
    let mut options = PortOptions::new("MarineMedium");
    let stock = root.with_file_name("Unreal Tournament 2004");
    options.ut2004_root = stock.is_dir().then_some(stock);
    let output = golem_bake::port(&source, None, &[], options.clone()).unwrap();
    check_yaw(&source, &options, &output);
    assert!(!output.files.contains_key(Path::new("bake_report.json")));
    let tmp =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("marine-bake-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    for (relative, bytes) in &output.files {
        let path = tmp.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(tmp.join("MarineMedium.bake_report.json")).unwrap())
            .unwrap();
    check_land_starts(&report);
    assert_eq!(report["agent"], "ArmorAnimsAgent.gem");
    let run = &report["slots"]["RunF"];
    assert_eq!(run["source_clip"], "RunFrwd02_SS");
    assert_eq!(run["agent_action"], "A_S_RunFrwd");
    assert_eq!(run["start_frame"], 5);
    assert!((run["rate"].as_f64().unwrap() - 26.7).abs() < 0.001);
    assert_eq!(run["deviation"], false);
    assert_eq!(report["slots"]["HitF"]["deviation"], true);
    assert_eq!(report["slots"]["TurnR"]["reversed"], true);
    assert!(report["reparent"]["max_world_delta_uu"].as_f64().unwrap() < 1e-4);
    assert!(report["reparent"]["max_world_delta_deg"].as_f64().unwrap() < 0.01);
    let psa = std::fs::read(tmp.join("MarineMedium/Models/MarineMedium.psa")).unwrap();
    let summary = inspect_psa(&psa).unwrap();
    assert!(summary
        .sequences
        .iter()
        .any(|(n, frames, fps)| n == "RunF" && *frames == 16 && (*fps - 26.7).abs() < 0.001));
    let script = std::fs::read_to_string(tmp.join("MarineMedium/Classes/MarineMedium.uc")).unwrap();
    assert!(script.contains("SEQ=RunF TIME=0.2500 FUNCTION=PlayFootStepLeft"));
    assert!(script.contains("SEQ=RunF TIME=0.7500 FUNCTION=PlayFootStepRight"));
    let ch = &output.character;
    let original = load_unreal2_source(&source, None, &[]).unwrap();
    assert_eq!(ch.mesh.vertices, original.closure.character.mesh.vertices);
    assert_eq!(
        ch.skeleton.bone_count(),
        original.closure.character.skeleton.bone_count()
    );
    let pelvis = ch.skeleton.bone_index("Bip01 Pelvis").unwrap();
    for side in ["L", "R"] {
        let thigh = ch
            .skeleton
            .bone_index(&format!("Bip01 {side} Thigh"))
            .unwrap();
        assert_eq!(ch.skeleton.bones[thigh].parent, pelvis as i32);
    }
    let anim = |name| ch.animations.iter().find(|a| a.name == name).unwrap();
    assert_eq!(anim("DodgeF").num_frames, 30);
    assert_eq!(anim("Jump_Land").num_frames, 6);
    assert_eq!(
        report["slots"]["Rifle_Aimed"]["agent_action"],
        "U_N_LG_Fire"
    );
    assert_eq!(
        report["slots"]["Rifle_Burst"]["agent_action"],
        "U_N_LG_FireRapid"
    );
    let rig = unrealizer_core::ut2004_port::Rig::new(&ch.mesh);
    let idle = rig.locals_at(anim("Idle_Rifle"), 0.);
    let fire = anim("Rifle_Aimed");
    let spine = rig.bone("Bip01 Spine1").unwrap();
    let shot = rig.locals_at(fire, 3.);
    let src = rig.locals_at(anim("ArmorAnimsStill_FrRp01.LG"), 0.);
    let expected = unrealizer_core::ut2004_port::pose::qslerp(idle[spine].0, src[spine].0, 0.5);
    let dot = unrealizer_core::ut2004_port::pose::qdot;
    assert!(dot(shot[spine].0, expected).abs() > 0.999999);
    for i in 0..fire.num_frames {
        let pose = rig.locals_at(fire, i as f32);
        assert!(dot(pose[pelvis].0, idle[pelvis].0).abs() > 0.999999);
    }
    for t in &anim("RunF").tracks {
        let src = anim("ArmorAnimsRunFrwd02.SS")
            .tracks
            .iter()
            .find(|src| src.bone == t.bone)
            .unwrap();
        assert_eq!(t.rotations.first(), src.rotations.get(5));
        assert_eq!(t.translations.first(), src.translations.get(5));
    }
    std::fs::remove_dir_all(tmp).unwrap();
}
