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
    assert!(uc.contains("Turns(3)=(MinDegrees=135,LeftClip=TurnL,RightClip=TurnR,BlendIn="));
    assert_eq!(uc.matches(",LeftClip=TurnL,").count(), 4);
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
        "Slot=Rifle_Burst,Clip=U2_Rifle_Burst,BlendIn=0.07538,Hold=0,BlendOut=0.12,bLoop=True"
    ));
    assert!(uc.contains("Slot=Weapon_Switch,Clip=Weapon_Switch,"));
    let report = &output.files[&PathBuf::from(format!("{name}.bake_report.json"))];
    let report: serde_json::Value = serde_json::from_slice(report).unwrap();
    // With stock's arms in every clip nothing has to hold or drop the gun.
    if report["stock_held"] == true {
        for row in ["    Holds(", "bClearUpper=True", "bPreMasked=True"] {
            assert!(!uc.contains(row), "{row}");
        }
        for clip in ["RunL", "RunR", "Idle_Rifle", "Rifle_Aimed", "Weapon_Switch"] {
            assert!(
                report["slots"][clip]["stock_arms"]["clip"] == clip,
                "{clip}"
            );
        }
    }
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

/// On every frame of these clips the gun points the way one of UT2004's own
/// characters points it in that clip, with the front hand at the same place
/// on it and the chest turned as far, and it never moves in the hand that
/// holds it.
fn check_stock_hold(output: &PortOutput, options: &PortOptions, (file, mesh): (&str, &str)) {
    use unrealizer_core::ut2004_port::pose::{add, dot, len, qconj, qrot, sub};
    use unrealizer_core::ut2004_port::Rig;
    let Some(root) = &options.ut2004_root else {
        return;
    };
    let bytes = std::fs::read(root.join("Animations").join(file)).unwrap();
    let package = unrealizer_core::package::Package::parse(&bytes).unwrap();
    let stock =
        unrealizer_core::assets::ue2::read_character_named(&package, &bytes, Some(mesh)).unwrap();
    // The barrel, the front hand's knuckles as the gun sees them, and the line
    // between the shoulders seen from above.
    let holds = |ch: &unrealizer_core::ir::IrCharacter, gun: &str, fingers: usize, clip: &str| {
        let rig = Rig::new(&ch.mesh);
        let seq = ch.animations.iter().find(|a| a.name == clip).unwrap();
        let bone = |name: &str| rig.bone(name).unwrap();
        let (gun, hand) = (bone(gun), bone("Bip01 L Hand"));
        assert_eq!(rig.parents[gun] as usize, bone("Bip01 R Hand"));
        let knuckle = ["1", "2", "0"]
            .iter()
            .find_map(|finger| rig.bone(&format!("Bip01 L Finger{finger}")))
            .unwrap();
        let mut reach = [0.; 3];
        reach[fingers] = len(rig.bind_local[knuckle].1) * rig.to_pawn.scale[0];
        (0..seq.num_frames)
            .map(|f| {
                let g = rig.globals_at(Some(seq), f as f32);
                let turn = rig.bone_rot_pawn(&g, gun);
                let at = add(
                    rig.bone_pawn(&g, hand),
                    qrot(rig.bone_rot_pawn(&g, hand), reach),
                );
                let from_gun = sub(at, rig.bone_pawn(&g, gun));
                let [r, l] = ["R", "L"].map(|s| bone(&format!("Bip01 {s} UpperArm")));
                let across = sub(rig.bone_pawn(&g, r), rig.bone_pawn(&g, l));
                (
                    qrot(turn, [0., 0., -1.]),
                    qrot(qconj(turn), from_gun),
                    across[0].atan2(across[1]).to_degrees(),
                )
            })
            .collect::<Vec<_>>()
    };
    let mut off = Vec::new();
    for clip in [
        "Idle_Rifle",
        "Idle_Biggun",
        "RunF",
        "RunB",
        "RunL",
        "RunR",
        "WalkF",
        "WalkL",
        "Crouch",
        "CrouchF",
        "CrouchB",
        "CrouchL",
        "TurnL",
    ] {
        let theirs = holds(&stock, "Bone_weapon", 0, clip);
        for (f, (barrel, front, chest)) in holds(&output.character, "ut_righthand", 1, clip)
            .into_iter()
            .enumerate()
        {
            let best = theirs
                .iter()
                .map(|(b, at, theirs)| {
                    let angle = dot(barrel, *b).clamp(-1., 1.).acos().to_degrees();
                    let chest = (chest - theirs + 180.).rem_euclid(360.) - 180.;
                    (angle, len(sub(front, *at)), chest)
                })
                .min_by(|a, b| (a.0 + a.1).total_cmp(&(b.0 + b.1)))
                .unwrap();
            // A shoulder reaches forward for the gun, up to 20 degrees of this,
            // and the chest sways as Unreal II has it, which the owner accepts.
            // Unreal II's own chests are 40 to 65 off.
            if best.0 > 6. || best.1 > 4. || best.2.abs() > 35. {
                off.push(format!("{clip} frame {f}: {best:.1?}"));
            }
        }
    }
    assert!(off.is_empty(), "{mesh}: {off:#?}");

    // A side run carries its feet sideways under hips that stay near the
    // chest. Unreal II's own turns them 60 degrees to where the pawn goes.
    let rig = Rig::new(&output.character.mesh);
    let bone = |name: &str| rig.bone(name).unwrap();
    for (clip, side) in [("RunL", -1.), ("RunR", 1.)] {
        let mut anims = output.character.animations.iter();
        let seq = anims.find(|a| a.name == clip).unwrap();
        let poses: Vec<_> = (0..seq.num_frames)
            .map(|f| rig.globals_at(Some(seq), f as f32))
            .collect();
        // The lower foot is on the ground and moves against the body.
        let travel = poses.windows(2).fold([0.; 3], |sum, g| {
            let feet = ["Bip01 L Foot", "Bip01 R Foot"].map(bone);
            let low = feet
                .into_iter()
                .min_by(|&a, &b| {
                    let height = |i| rig.bone_pawn(&g[0], i)[2];
                    height(a).total_cmp(&height(b))
                })
                .unwrap();
            let step = sub(rig.bone_pawn(&g[0], low), rig.bone_pawn(&g[1], low));
            add(sum, step)
        });
        let off = travel[0].atan2(side * travel[1]).to_degrees();
        assert!(off.abs() < 20., "{clip} drifts {off} degrees");
        for g in &poses {
            let yaw = |part: &str| {
                let [r, l] = ["R", "L"].map(|s| bone(&format!("Bip01 {s} {part}")));
                let across = sub(rig.bone_pawn(g, r), rig.bone_pawn(g, l));
                across[0].atan2(across[1]).to_degrees()
            };
            let twist = (yaw("UpperArm") - yaw("Thigh") + 180.).rem_euclid(360.) - 180.;
            assert!(twist.abs() < 50., "{clip} twists {twist} degrees");
        }
    }

    // An elbow is a hinge about the bones' +Z with +Y down the arm. Anything
    // else is an upper arm rolled in its shoulder, which opens a hole there.
    let rig = Rig::new(&output.character.mesh);
    for seq in &output.character.animations {
        if !seq.name.starts_with("Run") && !seq.name.contains("Rifle") {
            continue;
        }
        for side in ["R", "L"] {
            let [upper, mid, end] =
                ["UpperArm", "Forearm", "Hand"].map(|b| rig.bone(&format!("Bip01 {side} {b}")));
            let (upper, mid, end) = (upper.unwrap(), mid.unwrap(), end.unwrap());
            for f in 0..seq.num_frames {
                let g = rig.globals_at(Some(seq), f as f32);
                let fore = sub(rig.bone_pawn(&g, end), rig.bone_pawn(&g, mid));
                let fore = qrot(qconj(rig.bone_rot_pawn(&g, upper)), fore);
                let off = (fore[2] / len(fore)).asin().to_degrees();
                assert!(off.abs() < 3., "{} {side} frame {f}: {off}", seq.name);
            }
        }
    }
}

/// Every standing clip puts the feet on one floor, whichever agent it is from.
fn check_one_floor(output: &PortOutput) {
    let rig = unrealizer_core::ut2004_port::Rig::new(&output.character.mesh);
    let low = |clip: &str| {
        let anims = &output.character.animations;
        let seq = anims.iter().find(|a| a.name == clip).unwrap();
        rig.skin_pawn(&rig.globals_at(Some(seq), 0.), 1)
            .iter()
            .fold(f32::MAX, |low, p| low.min(p[2]))
    };
    let off = low("Idle_Rest") - low("Idle_Rifle");
    assert!(off.abs() < 1., "resting pose is {off} UU off the floor");
}

fn check_parity(report: &serde_json::Value) {
    assert_eq!(report["parity_passed"], true);
    let slots = report["slots"].as_object().unwrap();
    let skipped = slots.values().filter(|s| s["deviation"] == true).count();
    assert_eq!(report["deviation_skipped"], skipped);
    assert_eq!(report["measured_slots"], slots.len() - skipped);
    assert!(slots.len() > skipped);
    for (name, slot) in slots {
        let p = &slot["parity"];
        if slot["deviation"] == true {
            assert!(p.is_null(), "{name}");
            assert!(!slot["reason"].as_str().unwrap().is_empty());
            continue;
        }
        assert_eq!(p["passed"], true, "{name}: {p}");
        assert_eq!(p["reference_frames"], p["frames"]);
        assert_eq!(p["duration_tolerance_frames"], 0.5);
        assert_eq!(p["position_tolerance_uu"], 0.001);
        let exact = slot["envelope"].is_null();
        assert_eq!(p["rotation_tolerance_deg"], if exact { 0.01 } else { 0.5 });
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
        if report["stock_held"] == true && "LR".contains(suffix) {
            assert_eq!(land["deviation"], true);
            continue;
        }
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
        check_one_floor(&output);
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
            check_stock_hold(&output, &options, ("SkaarjAnims.ukx", "Skaarj2"));
            assert!(uc.contains("Idles(2)=(WeaponIdle=Idle_Rifle,Clip=U2_Idle3,Weight=1)"));
            assert!(uc.contains("Idles(5)=(WeaponIdle=Idle_Biggun,Clip=U2_BiggunIdle3,Weight=1)"));
            // These two look right round behind, away from the gun.
            for gone in ["Idle4", "Idle5"] {
                assert!(!uc.contains(gone), "{gone}");
            }
            assert!(uc.contains("PitchLimit=115,YawLimit=115"));
            assert!(uc.contains("PitchSpeed=15,YawSpeed=15"));
            assert!(uc.contains("Scale=0,Limit=0,Speed=0"));
            assert!(uc.contains(
                "Slot=RunL,Clip=RunL,BlendIn=0.4,Hold=0,BlendOut=0.4,bSyncAnimAll=True)"
            ));
            check_land_starts(&report);
            // Stock's side steps need no turned hips.
            let stock = report["stock_held"] == true;
            assert_eq!(
                rules["strafes"].as_array().unwrap().len(),
                if stock { 0 } else { 4 }
            );
            for st in rules["strafes"].as_array().unwrap() {
                let run = st["sequence"].as_str().unwrap().starts_with("Run");
                assert_eq!(
                    st["child"],
                    if run { "RunFrwd05_SM" } else { "WalkFrwd01_SM" }
                );
                assert_eq!(st["clear_anim_upper"], false);
                assert!(st["yaw_deg"].is_null() && st["baked"] == false);
            }
            for slot in ["CrouchL", "CrouchR"] {
                let info = &report["slots"][slot];
                let (action, reason) = if stock {
                    ("stock", "turns the hips")
                } else {
                    ("A_D_WalkFrwd", "both strafes")
                };
                assert_eq!(info["agent_action"], action);
                assert!(info["reason"].as_str().unwrap().contains(reason));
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
    assert_eq!(action("RunL")["sync_anim_all"], true);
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
    assert!(!uc.contains("StillClip="));
    // The large-weapon branch, which steps left both ways.
    for slot in ["TurnL", "TurnR"] {
        assert_eq!(report["slots"][slot]["agent_action"], "A_S_TurnLeftLarge");
    }
    // Unreal II has no crouched turn, so stock's steps fill in.
    assert!(uc.contains(
        "Turns(4)=(MinDegrees=0,LeftClip=Crouch_TurnL,RightClip=Crouch_TurnR,bCrouched=True,BlendIn=0.4,"
    ));
    assert_eq!(
        report["slots"]["Crouch_TurnL"]["source_clip"],
        "MercMaleD.Crouch_TurnL"
    );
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
    // The mesh is resized so it ends up at the stock character's MESH SCALE.
    let k = report["mesh_rescale"].as_f64().unwrap() as f32;
    let source_vertices = &original.closure.character.mesh.vertices;
    assert_eq!(ch.mesh.vertices.len(), source_vertices.len());
    for (a, b) in ch.mesh.vertices.iter().zip(source_vertices) {
        assert_eq!((a.normal, a.uv), (b.normal, b.uv));
        assert_eq!(a.influences, b.influences);
        for (x, y) in a.position.iter().zip(b.position) {
            assert!((x - y * k).abs() < 1e-4, "{x} {y} {k}");
        }
    }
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
    assert!((0.1..=25.).contains(&distance), "{distance}");
    assert_eq!(
        script
            .matches("BONE=\"ut_righthand\" TAG=\"righthand\"")
            .count(),
        1
    );
    assert!(script.contains("BONE=\"ut_lefthand\" TAG=\"Bip01 L Hand\""));
    check_stock_hold(&output, &options, ("HumanMaleA.ukx", "MercMaleD"));
    let pelvis = ch.skeleton.bone_index("Bip01 Pelvis").unwrap();
    for side in ["L", "R"] {
        let thigh = ch
            .skeleton
            .bone_index(&format!("Bip01 {side} Thigh"))
            .unwrap();
        assert_eq!(ch.skeleton.bones[thigh].parent, pelvis as i32);
    }
    let anim = |name| ch.animations.iter().find(|a| a.name == name).unwrap();
    let orig_anim = |name| {
        original
            .closure
            .character
            .animations
            .iter()
            .find(|a| a.name == name)
            .unwrap()
    };
    assert!(
        ch.animations.len() < 150,
        "unused source clips should be pruned (got {})",
        ch.animations.len()
    );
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
    let orig_rig = unrealizer_core::ut2004_port::Rig::new(&original.closure.character.mesh);
    let src = orig_rig.locals_at(orig_anim("ArmorAnimsStill_FrRp01.LG"), 0.);
    let expected = unrealizer_core::ut2004_port::pose::qslerp(idle[spine].0, src[spine].0, 0.5);
    // The chest and hips face where stock's do, a turn about the vertical, so
    // what is left of Unreal II's own shot is how far each of them leans, to within
    // a degree: the chest turns about the body's own vertical, which leans a little.
    let same_lean = |bone: usize, frame: f32, shot, expected| {
        use unrealizer_core::ut2004_port::pose::{qconj, qrot};
        let g = rig.globals_at(Some(fire), frame);
        let parent = ch.skeleton.bones[bone].parent as usize;
        let up = qrot(qconj(rig.bone_rot_pawn(&g, parent)), [0., 0., 1.]);
        let [is, was] = [shot, expected].map(|q| qrot(qconj(q), up));
        let lean: f32 = (0..3).map(|i| is[i] * was[i]).sum();
        assert!(lean > 0.9998, "bone {bone} frame {frame}: {is:?} {was:?}");
    };
    same_lean(spine, 3., shot[spine].0, expected);
    for i in 0..fire.num_frames {
        let pose = rig.locals_at(fire, i as f32);
        same_lean(pelvis, i as f32, pose[pelvis].0, idle[pelvis].0);
    }
    for t in &anim("RunF").tracks {
        let name = &ch.skeleton.bones[t.bone].name;
        // What turns with the chest or hangs from it is checked above.
        if [
            "Bip01", "Pelvis", "Spine", "Spine1", "Spine2", "Neck", "Head", "Thigh", "Calf",
            "Foot", "Clavicle", "UpperArm", "Forearm", "Hand",
        ]
        .iter()
        .any(|part| name.ends_with(part))
        {
            continue;
        }
        let src = orig_anim("ArmorAnimsRunFrwd02.SS")
            .tracks
            .iter()
            .find(|src| src.bone == t.bone)
            .unwrap();
        assert_eq!(t.rotations.first(), src.rotations.get(5));
        let (got, want) = (
            t.translations.first().unwrap(),
            src.translations.get(5).unwrap(),
        );
        for (x, y) in got.iter().zip(want) {
            assert!(
                (x - y * k).abs() < 1e-4,
                "{name}: {got:?} vs {want:?} * {k}"
            );
        }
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
    let stock = root.with_file_name("Unreal Tournament 2004");
    opts.ut2004_root = stock.is_dir().then_some(stock);
    let output = golem_bake::port(&source, None, &[], opts.clone()).unwrap();
    let report: serde_json::Value =
        serde_json::from_slice(&output.files[Path::new("Aida.bake_report.json")]).unwrap();
    check_parity(&report);
    for name in ["Idle_Rest", "Gesture_Taunt01", "U2_Idle2"] {
        assert_eq!(report["slots"][name]["agent"], "Aida.gem", "{name}");
    }
    // Her own idle is unarmed, so the gun idles come from the donor.
    for name in [
        "Idle_Rifle",
        "Idle_Biggun",
        "RunF",
        "WalkF",
        "DodgeL",
        "Rifle_Aimed",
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
    assert!(uc.contains("IdleMin=3\n    IdleMax=5\n    IdleBlendIn=0.2"));
    assert!(uc.contains("Idles(0)=(WeaponIdle=Idle_Rifle,Clip=Idle_Rifle,Weight=1)"));
    assert!(uc.contains("Idles(1)=(WeaponIdle=Idle_Biggun,Clip=Idle_Biggun,Weight=1)"));
    assert!(!uc.contains("WeaponIdle=None"));
    assert!(uc.contains("Slot=DodgeL,Clip=DodgeL,BlendIn=0.3,Hold=0.7,BlendOut=0)"));
    assert!(uc.contains("Slot=WallDodgeL,Clip=WallDodgeL,BlendIn=0.3,Hold=0.7,BlendOut=0)"));
    assert!(uc.contains(
        "Look(1)=(Bone=\"Bip01 Spine2\",PitchScale=0.75,YawScale=0.75,PitchLimit=180,YawLimit=180"
    ));
    assert!(uc.contains("Look(3)=(Bone=\"Bip01 Head\",PitchScale=0.925,YawScale=0.925"));
    assert_eq!(uc.matches("bEye=True").count(), 2);
    assert!(uc.contains("LookCount=6"));
    assert_eq!(rules["idle_min_s"], 3.);
    assert_eq!(rules["idle_pool"].as_array().unwrap().len(), 2);
    check_stock_hold(&output, &opts, ("HumanFemaleA.ukx", "MercFemaleA"));
    assert!(output
        .summary
        .attach_tags
        .iter()
        .any(|tag| tag.tag == "righthand"));
}

#[test]
fn heavy_armor_whole_body_fire_and_single_hold_if_installed() {
    let Some(root) = unreal2_root() else { return };
    let source = root.join("Meshes/Characters/MarineHeavy/MarineHeavyBody.gem");
    if !source.is_file() {
        return;
    }
    let mut opts = PortOptions::new("MarineHeavy");
    opts.golem_rules_uc = true;
    let output = golem_bake::port(&source, Some("MarineHeavy_Default"), &[], opts).unwrap();
    let report: serde_json::Value =
        serde_json::from_slice(&output.files[Path::new("MarineHeavy.bake_report.json")]).unwrap();
    assert_eq!(report["agent"], "HeavyArmorAnimsAgent.gem");
    check_parity(&report);
    for (slot, action) in [
        ("Idle_Rifle", "A_S_Still"),
        ("Idle_Biggun", "A_S_Still"),
        ("Rifle_Burst", "U_N_LG_Fire"),
        ("Biggun_Burst", "U_N_SH_Fire"),
        ("U2_Rifle_AimedStill", "U_N_LG_FireStill"),
        ("U2_Biggun_BurstStill", "U_N_SH_FireStill"),
        ("U2_Crouch_AimedStill", "A_D_LG_Fire"),
    ] {
        assert_eq!(report["slots"][slot]["agent_action"], action, "{slot}");
        assert_eq!(report["slots"][slot]["deviation"], false, "{slot}");
    }
    let uc = check_runtime(&output);
    for row in [
        "Turns(0)=(MinDegrees=0,LeftClip=TurnL,RightClip=TurnR,BlendIn=0.2,Hold=0,BlendOut=0.2,bClearUpper=True)",
        "Slot=Rifle_Aimed,Clip=U2_Rifle_Aimed,BlendIn=0.07538,Hold=0,BlendOut=0.12,StillClip=U2_Rifle_AimedStill,StillBlendIn=0.1)",
        "Slot=Crouch_Aimed,Clip=U2_Crouch_Aimed,BlendIn=0.07538,Hold=0,BlendOut=0.12,StillClip=U2_Crouch_AimedStill,StillBlendIn=0.1)",
        "bLoop=True,StillClip=U2_Biggun_BurstStill,StillBlendIn=0.1)",
        "Holds(0)=(WeaponIdle=Idle_Rifle,Stance=Stand,Clip=U2_LG_AmbientAlert,BlendIn=0.3)",
        "Holds(1)=(WeaponIdle=Idle_Rifle,Stance=Run,Clip=U2_LG_AmbientAlertRun,BlendIn=0.3,bSyncAnimAll=True)",
        "Holds(2)=(WeaponIdle=Idle_Biggun,Stance=Stand,Clip=U2_LG_AmbientAlert,BlendIn=0.3)",
        "Holds(3)=(WeaponIdle=Idle_Biggun,Stance=Run,Clip=U2_LG_AmbientAlertRun,BlendIn=0.3,bSyncAnimAll=True)",
    ] {
        assert!(uc.contains(row), "{row}");
    }
    assert_eq!(uc.matches("    Holds(").count(), 4);
    assert_eq!(uc.matches(",StillClip=").count(), 6);
}

#[test]
fn cutscene_characters_are_led_by_their_donor_but_rest_as_themselves_if_installed() {
    let Some(root) = unreal2_root() else { return };
    for (name, file, asset, agent, rest) in [
        (
            "Isaak",
            "Isaak/Isaak.gem",
            "Isaak",
            "Isaak.gem",
            "IdleWaitBreathe01",
        ),
        (
            "Hawkins",
            "SectorCommander/SectorCommander.gem",
            "SectorCommander",
            "SectorCommanderAgent.gem",
            "Idle04",
        ),
        (
            "DaltonAtlantis",
            "Player/PlayerAtlantis.gem",
            "PlayerAtlantis",
            "PlayerAtlantisAgent.gem",
            "IdleBreathe01",
        ),
    ] {
        let source = root.join("Meshes/Characters").join(file);
        if !source.is_file() {
            continue;
        }
        let mut opts = PortOptions::new(name);
        opts.golem_donor_agent = Some("Armor".into());
        opts.golem_rules_uc = true;
        let stock = root.with_file_name("Unreal Tournament 2004");
        opts.ut2004_root = stock.is_dir().then_some(stock);
        let output = golem_bake::port(&source, Some(asset), &[], opts.clone()).unwrap();
        let report = &output.files[Path::new(&format!("{name}.bake_report.json"))];
        let report: serde_json::Value = serde_json::from_slice(report).unwrap();
        check_parity(&report);
        let idle = &report["slots"]["Idle_Rest"];
        assert_eq!(idle["agent"], agent, "{name}");
        assert_eq!(idle["source_clip"], rest, "{name}");
        for slot in ["Idle_Rifle", "RunF", "Rifle_Aimed", "DodgeL", "DeathF"] {
            assert_eq!(
                report["slots"][slot]["agent"], "ArmorAnimsAgent.gem",
                "{name} {slot}"
            );
        }
        check_stock_hold(&output, &opts, ("HumanMaleA.ukx", "MercMaleD"));
    }
}
