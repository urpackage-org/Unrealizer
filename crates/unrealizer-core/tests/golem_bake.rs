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

fn check_runtime(output: &PortOutput) -> &str {
    let name = &output.summary.package_name;
    let class = format!("U2AnimRules_{name}Mesh");
    let path = PathBuf::from(format!("U2AnimRuntime/Classes/{class}.uc"));
    let uc = std::str::from_utf8(&output.files[&path]).unwrap();
    assert!(uc.starts_with(&format!("class {class} extends U2AnimRules;\n\ndefaultproperties\n{{\n    MeshPath=\"{name}.{name}Mesh\"\n")));
    assert!(!uc.contains("schema_version") && !uc.contains("runtime_sequence"));
    assert!(uc.contains("TurnRateThreshold=5.493164\n    MoveThreshold=5\n    LandSpeed=100"));
    assert!(uc.contains(
        "Turns(7)=(MinDegrees=135,LeftClip=Crouch_TurnL,RightClip=Crouch_TurnR,bCrouched=True"
    ));
    assert!(uc.contains("Upper=(Spine1=\"Bip01 Spine1\",Spine2=\"Bip01 Spine2\",Neck=\"Bip01 Neck\",LeftClavicle=\"Bip01 L Clavicle\",RightClavicle=\"Bip01 R Clavicle\")"));
    let mut slots = std::collections::HashSet::new();
    for (i, line) in uc
        .lines()
        .filter(|s| s.starts_with("    Actions("))
        .enumerate()
    {
        let row = line
            .strip_prefix(&format!("    Actions({i})=(Slot="))
            .unwrap();
        let (slot, clip) = row.split_once(",Clip=").unwrap();
        assert!(!slot.starts_with("U2_") && slots.insert(slot));
        let clip = clip.split(',').next().unwrap();
        assert!(
            output.character.animations.iter().any(|a| a.name == clip),
            "{clip}"
        );
    }
    assert_eq!(slots.len(), 47);
    assert!(uc.contains(
        "Slot=Rifle_Burst,Clip=U2_Rifle_Burst,BlendIn=0.07538,Hold=0,BlendOut=0.12,bLoop=True)"
    ));
    assert!(
        uc.contains("Slot=Weapon_Switch,Clip=Weapon_Switch,")
            && uc.matches("bPreMasked=True").count() == 1
    );
    assert!(uc.contains(
        "Slot=Jump_Land,Clip=U2_Jump_Land,BlendIn=0.1,Hold=0.1,BlendOut=0,bPose=True,PoseFrame=0)"
    ));
    assert!(uc.contains("Slot=JumpF_Land,Clip=U2_JumpF_Land,BlendIn=0.1,Hold=0.1,BlendOut=0)"));
    for file in [
        "U2AnimRuntime/Classes/U2AnimDirector.uc",
        "U2AnimRuntime/Classes/U2AnimDriver.uc",
        "U2AnimRuntime/Classes/U2AnimRules.uc",
        "U2AnimRuntime/Classes/U2AnimMutator.uc",
        "System/U2AnimRuntime.int",
        "System/U2AnimRuntime.ucl",
    ] {
        assert!(output.files.contains_key(Path::new(file)), "{file}");
    }
    uc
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

fn check_parity(report: &serde_json::Value) {
    assert_eq!(report["parity_passed"], true);
    for (name, slot) in report["slots"].as_object().unwrap() {
        let p = &slot["parity"];
        if slot["deviation"] == true {
            assert!(p.is_null(), "{name}");
            continue;
        }
        assert_eq!(p["passed"], true, "{name}: {p}");
        assert_eq!(p["effective_fps"], slot["rate"]);
        assert_eq!(p["duration_s"], slot["duration_s"]);
        for unit in ["position_error_uu", "rotation_error_deg"] {
            let mean = p[format!("mean_{unit}")].as_f64().unwrap();
            let max = p[format!("max_{unit}")].as_f64().unwrap();
            assert!(mean >= 0. && mean <= max && max < 0.001, "{name}: {p}");
        }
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
    for (name, fps) in [("Aida", 34.5), ("SkaarjLight", 21.)] {
        let source = root.join(format!("Meshes/Characters/{name}/{name}.gem"));
        if !source.is_file() {
            continue;
        }
        let mut options = PortOptions::new(name);
        let stock = root.with_file_name("Unreal Tournament 2004");
        options.ut2004_root = stock.is_dir().then_some(stock);
        options.golem_rules_uc = name == "SkaarjLight";
        let output = golem_bake::port(&source, None, &[], options.clone()).unwrap();
        check_yaw(&source, &options, &output);
        let report: serde_json::Value =
            serde_json::from_slice(&output.files[Path::new(&format!("{name}.bake_report.json"))])
                .unwrap();
        assert_eq!(report["slots"]["RunF"]["rate"], fps);
        check_parity(&report);
        let rules: serde_json::Value =
            serde_json::from_slice(&output.files[Path::new(&format!("{name}.anim_rules.json"))])
                .unwrap();
        assert!(!output
            .files
            .contains_key(Path::new(&format!("U2AnimRules_{name}.uc"))));
        if !options.golem_rules_uc {
            assert!(!output.files.keys().any(|p| p.starts_with("U2AnimRuntime")));
        }
        if name == "SkaarjLight" {
            let uc = check_runtime(&output);
            assert!(uc.contains("SpeciesPath=\"xGame.SPECIESSkaarj\""));
            assert!(uc.contains("IdleMin=1\n    IdleMax=3"));
            assert!(uc.contains("Idles(4)=(WeaponIdle=None,Clip=U2_Idle5,Weight=1)"));
            assert!(uc.contains("PitchLimit=115,YawLimit=115"));
            assert!(uc.contains("PitchSpeed=15,YawSpeed=15"));
            assert!(uc.contains("Scale=0,Limit=0,Speed=0"));
            assert_eq!(uc.matches("bClearUpper=True").count(), 2);
            assert!(
                uc.contains("Slot=RunL,Clip=RunL,BlendIn=0.4,Hold=0,BlendOut=0.4,bSyncAnimAll=True,bClearUpper=True")
            );
            check_land_starts(&report);
            assert_eq!(rules["strafes"].as_array().unwrap().len(), 4);
            for st in rules["strafes"].as_array().unwrap() {
                let run = st["sequence"].as_str().unwrap().starts_with("Run");
                assert_eq!(
                    st["child"],
                    if run { "RunFrwd05_SM" } else { "WalkFrwd01_SM" }
                );
                assert_eq!(st["clear_anim_upper"], run);
                assert!(st["yaw_deg"].is_null() && st["baked"] == false);
            }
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
    options.golem_rules_uc = true;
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
    check_parity(&report);
    assert_eq!(report["agent"], "ArmorAnimsAgent.gem");
    let rules: serde_json::Value =
        serde_json::from_slice(&output.files[Path::new("MarineMedium.anim_rules.json")]).unwrap();
    assert_eq!(rules["idle_min_s"], 2.);
    assert_eq!(rules["idle_max_s"], 5.);
    assert_eq!(rules["idle_pool"].as_array().unwrap().len(), 6);
    assert_eq!(rules["turns"][3]["min_rot_units"], 24576);
    assert_eq!(rules["min_is_turning_rate"], 1000.);
    assert_eq!(rules["upper_mask"][1]["effective_alpha"], 0.75);
    assert_eq!(rules["aim"].as_array().unwrap().len(), 4);
    let neck = rules["aim"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["bone"] == "Bip01 Neck")
        .unwrap();
    assert_eq!(neck["clamp_deg"], serde_json::json!([80., 85., 0.]));
    let action = |name: &str| {
        rules["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["sequence"] == name)
            .unwrap()
    };
    assert_eq!(action("Rifle_Aimed")["baked_mask"], true);
    assert_eq!(action("DoubleJumpF")["runtime_sequence"], "U2_DodgeF");
    assert_eq!(action("JumpF_Land")["runtime_sequence"], "U2_JumpF_Land");
    assert_eq!(action("TurnL")["wait_blend_out"], true);
    assert_eq!(action("Rifle_Aimed")["runtime_sequence"], "U2_Rifle_Aimed");
    assert_eq!(
        action("U2_Rifle_Aimed")["duration_s"],
        serde_json::json!(20. / 30f32)
    );
    assert_eq!(action("U2_Rifle_Aimed")["baked_mask"], false);
    assert_eq!(action("U2_LG_AmbientRun")["sync_anim_all"], true);
    assert!((action("RunF")["blend_in_s"].as_f64().unwrap() - 0.2).abs() < 1e-6);
    assert!((action("DodgeF")["blend_out_s"].as_f64().unwrap() - 0.2).abs() < 1e-6);
    let uc = check_runtime(&output);
    assert!(uc.contains("SpeciesPath=\"xGame.SPECIES_Merc\""));
    assert!(uc.contains("IdleMin=2\n    IdleMax=5\n    IdleBlendIn=0.4\n    IdleBlendOut=0.2"));
    assert!(uc.contains("Idles(5)=(WeaponIdle=Idle_Biggun,Clip=U2_BiggunIdle3,Weight=1)"));
    assert!(uc.contains(
        "Slot=DoubleJumpF,Clip=U2_DodgeF,BlendIn=0.4,Hold=0.4,BlendOut=0.2,bPose=True,PoseFrame=0)"
    ));
    assert!(uc.contains(
        "Look(0)=(Bone=\"Bip01 Spine1\",PitchScale=0.5,YawScale=0.5,PitchLimit=20,YawLimit=20"
    ));
    assert!(uc.contains("PitchSpeed=8,YawSpeed=6,PitchAxis=(X=0,Y=0,Z=1),YawAxis=(X=0,Y=-1,Z=0),bHead=True,bEye=False,BlendIn=0.1)"));
    assert!(uc.contains("LookCount=4"));
    assert!(uc.contains("Slot=RunF,Clip=RunF,BlendIn=0.2,Hold=0,BlendOut=0.2,bSyncAnimAll=True"));
    assert!(uc.contains("RifleRun=(Clip=U2_LG_AmbientRun,BlendIn=0.5)"));
    let run = &report["slots"]["RunF"];
    assert_eq!(run["source_clip"], "RunFrwd02_SS");
    assert_eq!(run["agent_action"], "A_S_RunFrwd");
    assert_eq!(run["start_frame"], 5);
    assert_eq!(run["playback"][0]["source_fps"], 30.);
    assert_eq!(run["playback"][0]["child_fps"], 30.);
    assert_eq!(run["playback"][0]["script_fps"], 21.);
    assert!((run["duration_s"].as_f64().unwrap() - 16. / 18.69).abs() < 1e-6);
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
    let original = load_unreal2_source(&source, None, &[]).unwrap();
    assert_eq!(ch.mesh.vertices, original.closure.character.mesh.vertices);
    let original_bones = &original.closure.character.skeleton.bones;
    assert!(ch
        .skeleton
        .bones
        .iter()
        .zip(original_bones)
        .all(|(a, b)| a.name == b.name));
    for (i, b) in ch
        .skeleton
        .bones
        .iter()
        .enumerate()
        .skip(original_bones.len())
    {
        assert!(b.name.starts_with("ut_") && (b.parent as usize) < original_bones.len());
        assert!(!ch
            .skeleton
            .bones
            .iter()
            .any(|child| child.parent == i as i32));
    }
    let socket = &ch.skeleton.bones[ch.skeleton.bone_index("ut_righthand").unwrap()];
    assert_eq!(
        ch.skeleton.bones[socket.parent as usize].name,
        "Bip01 R Hand"
    );
    let distance = unrealizer_core::ut2004_port::pose::len(socket.bind_translation);
    assert!((0.1..=14.).contains(&distance));
    assert_eq!(
        script
            .matches("BONE=\"ut_righthand\" TAG=\"righthand\"")
            .count(),
        1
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

#[test]
fn aida_with_merc_fem_donor_preserves_personality_if_installed() {
    let Some(root) = unreal2_root() else { return };
    let source = root.join("Meshes/Characters/Aida/Aida.gem");
    if !source.is_file() {
        return;
    }
    let mut opts = PortOptions::new("Aida");
    opts.golem_donor_agent = Some("MercFem".into());
    opts.golem_rules_uc = true;
    let output = golem_bake::port(&source, None, &[], opts).unwrap();
    let report: serde_json::Value =
        serde_json::from_slice(&output.files[Path::new("Aida.bake_report.json")]).unwrap();
    check_parity(&report);
    for name in [
        "Idle_Rifle",
        "Idle_Rest",
        "gesture_point",
        "Gesture_Taunt01",
        "U2_Idle2",
    ] {
        assert_eq!(report["slots"][name]["agent"], "Aida.gem", "{name}");
    }
    for name in [
        "RunF",
        "WalkL",
        "DodgeL",
        "Weapon_Switch",
        "Rifle_Aimed",
        "U2_LG_AmbientRun",
        "DeathF",
    ] {
        assert_eq!(
            report["slots"][name]["agent"], "MercFemAnimsAgent.gem",
            "{name}"
        );
    }
    assert_eq!(report["slots"]["DodgeL"]["source_clip"], "FlipLeft_Fr01_LG");
    let rules: serde_json::Value =
        serde_json::from_slice(&output.files[Path::new("Aida.anim_rules.json")]).unwrap();
    let uc = check_runtime(&output);
    assert!(uc.contains("IdleMin=3\n    IdleMax=5\n    IdleBlendIn=0.5"));
    assert!(uc.contains("Idles(0)=(WeaponIdle=None,Clip=Idle_Rest,Weight=3)"));
    assert!(uc.contains("Slot=DodgeL,Clip=DodgeL,BlendIn=0.3,Hold=0.7,BlendOut=0)"));
    assert!(uc.contains("Slot=WallDodgeL,Clip=WallDodgeL,BlendIn=0.3,Hold=0.7,BlendOut=0)"));
    assert!(uc.contains(
        "Look(1)=(Bone=\"Bip01 Spine2\",PitchScale=0.75,YawScale=0.75,PitchLimit=180,YawLimit=180"
    ));
    assert!(uc.contains("Look(3)=(Bone=\"Bip01 Head\",PitchScale=0.925,YawScale=0.925"));
    assert_eq!(uc.matches("bEye=True").count(), 2);
    assert!(uc.contains("LookCount=6"));
    assert_eq!(rules["idle_min_s"], 3.);
    assert_eq!(rules["idle_pool"][0]["weight"], 3);
    assert!(output
        .summary
        .attach_tags
        .iter()
        .any(|tag| tag.tag == "righthand"));
}
