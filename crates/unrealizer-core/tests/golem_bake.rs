// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

use std::path::Path;

use unrealizer_core::assets::psk::inspect_psa;
use unrealizer_core::ut2004_port::{golem_bake, PortOptions};

#[test]
fn marine_medium_agent_bake_if_installed() {
    let root =
        Path::new("/home/jaredf/.local/share/Steam/steamapps/common/Unreal II The Awakening");
    if !root.is_dir() {
        return;
    }
    let source = root.join("Meshes/Characters/MarineMedium/MarineMediumBody.gem");
    let mut options = PortOptions::new("MarineMedium");
    let stock = root.with_file_name("Unreal Tournament 2004");
    options.ut2004_root = stock.is_dir().then_some(stock);
    let output = golem_bake::port(&source, None, &[], options).unwrap();
    let tmp =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("marine-bake-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    for (relative, bytes) in &output.files {
        let path = tmp.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(tmp.join("bake_report.json")).unwrap()).unwrap();
    assert_eq!(report["agent"], "ArmorAnimsAgent.gem");
    let run = &report["slots"]["RunF"];
    assert_eq!(run["source_clip"], "RunFrwd02_SS");
    assert_eq!(run["agent_action"], "A_S_RunFrwd");
    assert_eq!(run["start_frame"], 5);
    assert!((run["rate"].as_f64().unwrap() - 18.69).abs() < 0.001);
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
        .any(|(n, frames, fps)| n == "RunF" && *frames == 16 && (*fps - 18.69).abs() < 0.001));
    let script = std::fs::read_to_string(tmp.join("MarineMedium/Classes/MarineMedium.uc")).unwrap();
    assert!(script.contains("SEQ=RunF TIME=0.2500 FUNCTION=PlayFootStepLeft"));
    assert!(script.contains("SEQ=RunF TIME=0.7500 FUNCTION=PlayFootStepRight"));
    let ch = &output.character;
    let original = unrealizer_core::ut2004_port::load_unreal2_source(&source, None, &[]).unwrap();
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
