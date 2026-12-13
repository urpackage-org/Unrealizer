// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Automated perfection regression suite for cross-game UT2004 character ports.
//!
//! Fast non-ignored tests run on every `cargo test --workspace` invocation and
//! guard zero non-finite vertices, zero bone detaches, zero single-frame
//! quaternion snaps, calibrated `ut_righthand` attach points, and full texture
//! resolution on real UE1/UE2/UE3 test assets. The `#[ignore]` full-roster gate
//! runs `scripts/parity_gate.py` against all local UT99/UC2/UT3/UT2004 installs.

use std::path::PathBuf;
use std::process::Command;

use unrealizer_core::ir::{IrAnimSequence, IrCharacter};
use unrealizer_core::test_support::test_asset;
use unrealizer_core::ut2004_port::pose::{len, qangle_deg, sub, Rig};
use unrealizer_core::ut2004_port::{
    load_uc2_source, load_unreal2_source, load_ut3_source, load_ut99_source, port_bundle_to_ut2004,
    CheckStatus, PortOptions, PortOutput,
};

fn is_tracked_child(rig: &Rig<'_>, idx: usize) -> Option<(usize, usize, f32)> {
    let p = *rig.parents.get(idx)?;
    if p <= 0 {
        return None;
    }
    let b = &rig.mesh.skeleton.bones[idx];
    let n = b.name.to_ascii_lowercase();
    let tok = n
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|t| matches!(t, "nub" | "end" | "tip" | "ring"));
    if n.starts_with("ut_")
        || n.starts_with("b_ik_")
        || n.contains("blades")
        || n.contains("weapon")
        || tok
        || n.contains("hips")
        || n.contains("pelvis")
        || n.contains("finger")
        || n.contains("thumb")
        || n.contains("index")
        || n.contains("middle")
        || n.contains("pinky")
        || n.contains("toe")
        || n.contains("tongue")
        || n.contains("jaw")
        || n.contains("brow")
        || n.contains("eyelid")
        || n.contains("cheek")
        || n.contains("lip")
    {
        return None;
    }
    let d = len(sub(
        rig.bone_pawn(&rig.bind_global, idx),
        rig.bone_pawn(&rig.bind_global, p as usize),
    ));
    (d > 2.0).then_some((idx, p as usize, d))
}

fn is_smooth_loop(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(n.as_str(), "idle_rest" | "idle_rifle" | "idle_biggun")
        || n.starts_with("run")
        || n.starts_with("walk")
        || n.starts_with("crouch")
        || n.starts_with("swim")
        || n == "turnl"
        || n == "turnr"
}

fn assert_character_clean(label: &str, ch: &IrCharacter, anims: &[IrAnimSequence]) {
    let rig = Rig::new(&ch.mesh);
    let bind_pts = rig.skin_pawn(&rig.bind_global, 1);
    assert!(
        !bind_pts.is_empty(),
        "{label}: expected non-empty skinned bind vertices"
    );
    let tracked: Vec<(usize, usize, f32)> = (0..ch.mesh.skeleton.bones.len())
        .filter_map(|i| is_tracked_child(&rig, i))
        .collect();
    assert!(
        ch.mesh
            .skeleton
            .bones
            .iter()
            .any(|b| b.name.eq_ignore_ascii_case("ut_righthand")),
        "{label}: expected calibrated `ut_righthand` leaf bone"
    );

    for seq in anims {
        let nf = seq.num_frames.max(1);
        let smooth = is_smooth_loop(&seq.name);
        let mut prev_rots: Option<Vec<[f32; 4]>> = None;
        for f in 0..nf {
            let g = rig.globals_at(Some(seq), f as f32);
            let pts = rig.skin_pawn(&g, 1);
            assert!(
                pts.iter()
                    .all(|p| p[0].is_finite() && p[1].is_finite() && p[2].is_finite()),
                "{label} {} f={f}: non-finite skinned vertex",
                seq.name
            );
            for &(b, p, bind_d) in &tracked {
                let d = len(sub(rig.bone_pawn(&g, b), rig.bone_pawn(&g, p)));
                let diff = (d - bind_d).abs();
                assert!(
                    !(diff > 4.0 && diff / bind_d > 0.15),
                    "{label} {} f={f}: bone `{}` stretched {d:.2} vs bind {bind_d:.2}",
                    seq.name,
                    ch.mesh.skeleton.bones[b].name
                );
            }
            if smooth && nf > 2 {
                let rots: Vec<[f32; 4]> = (0..ch.mesh.skeleton.bones.len())
                    .map(|b| rig.bone_rot_pawn(&g, b))
                    .collect();
                if let Some(prev) = &prev_rots {
                    for (b, (&r0, &r1)) in prev.iter().zip(rots.iter()).enumerate() {
                        let bn = ch.mesh.skeleton.bones[b].name.to_ascii_lowercase();
                        if bn.starts_with("ut_") || bn.contains("weapon") {
                            continue;
                        }
                        let ang = qangle_deg(r0, r1);
                        assert!(
                            ang.is_finite() && ang <= 110.0,
                            "{label} {} f={f}: bone `{}` snapped {ang:.1} deg",
                            seq.name,
                            ch.mesh.skeleton.bones[b].name
                        );
                    }
                }
                prev_rots = Some(rots);
            }
        }
    }
}

fn assert_righthand_attach(label: &str, pkg_name: &str, out: &PortOutput) {
    let uc_path = PathBuf::from(format!("{pkg_name}/Classes/{pkg_name}.uc"));
    let uc = String::from_utf8_lossy(out.files.get(&uc_path).expect("generated .uc"));
    assert!(
        uc.contains("#exec MESH ATTACHNAME")
            && uc.contains("BONE=\"ut_righthand\"")
            && uc.contains("TAG=\"righthand\""),
        "{label}: missing righthand ATTACHNAME in .uc:\n{uc}"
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
    let tmp = std::env::temp_dir().join(format!("unrealizer_parity_perf_{}", std::process::id()));
    let anims = tmp.join("Animations");
    std::fs::create_dir_all(&anims).expect("create temp Animations");
    let dst = anims.join("HumanFemaleA.ukx");
    let _ = std::fs::remove_file(&dst);
    std::fs::copy(&stock_ukx, &dst).expect("copy HumanFemaleA");
    let _guard = TempDirGuard(tmp.clone());
    f(tmp);
}

fn check_ported_output(
    label: &str,
    pkg_name: &str,
    out: &PortOutput,
    require_upl_skins: bool,
    require_tga: bool,
) {
    assert_righthand_attach(label, pkg_name, out);
    assert!(
        out.summary.upl_audit.menu_lock_errors.is_empty(),
        "{label}: UPL menu_lock_errors: {:?}",
        out.summary.upl_audit.menu_lock_errors
    );
    assert!(
        out.summary.upl_audit.duplicate_names.is_empty(),
        "{label}: UPL duplicate_names: {:?}",
        out.summary.upl_audit.duplicate_names
    );
    if require_upl_skins {
        assert!(
            out.summary.upl_audit.is_clean(),
            "{label}: UPL audit errors: {:?}",
            out.summary.upl_audit
        );
    }
    if let Some(ref ver) = out.summary.verification {
        assert_ne!(
            ver.overall,
            CheckStatus::Fail,
            "{label}: verification failed: {ver:#?}"
        );
    }
    if require_tga {
        let has_tga = out
            .files
            .keys()
            .any(|p| p.extension().is_some_and(|e| e == "tga"));
        assert!(has_tga, "{label}: expected exported .tga skins");
    }
    assert_character_clean(label, &out.character, &out.character.animations);
}

#[test]
fn perfection_gate_on_real_test_assets() {
    with_temp_ut2004_root(|ut2004_root| {
        let mut ran = 0usize;

        // 1. Unreal II (Aida.gem without external .utx skins folder)
        if let Some(gem) = test_asset(env!("CARGO_MANIFEST_DIR"), "Aida.gem") {
            let bundle = load_unreal2_source(&gem, Some("Aida"), &[]).expect("load Aida.gem");
            let mut opts = PortOptions::new("PerfAida");
            opts.ut2004_root = Some(ut2004_root.clone());
            let out = port_bundle_to_ut2004(bundle, &opts).expect("port Aida.gem");
            assert!(
                !out.character.animations.is_empty(),
                "Aida should port non-empty clips"
            );
            check_ported_output("Unreal2 Aida", "PerfAida", &out, false, false);
            ran += 1;
        }

        // 2. Unreal Championship 2 (K_Female.ukx + T_CharacterSkins.utx)
        if let (Some(ukx), Some(skins)) = (
            test_asset(env!("CARGO_MANIFEST_DIR"), "K_Female.ukx"),
            test_asset(env!("CARGO_MANIFEST_DIR"), "T_CharacterSkins.utx"),
        ) {
            let bundle = load_uc2_source(&ukx, Some("lauren_body"), None, false, &[skins])
                .expect("load K_Female");
            let mut opts = PortOptions::new("PerfLauren");
            opts.ut2004_root = Some(ut2004_root.clone());
            let out = port_bundle_to_ut2004(bundle, &opts).expect("port K_Female");
            assert!(
                !out.character.animations.is_empty(),
                "UC2 lauren should port non-empty clips"
            );
            check_ported_output("UC2 lauren", "PerfLauren", &out, true, true);
            ran += 1;
        }

        // 3. Unreal Tournament 3 (CH_Krall_Cine.upk without sibling CH_Krall_Male.upk)
        if let Some(upk) = test_asset(env!("CARGO_MANIFEST_DIR"), "CH_Krall_Cine.upk") {
            let bundle = load_ut3_source(&upk, None, &[]).expect("load CH_Krall_Cine");
            let mut opts = PortOptions::new("PerfKrall");
            opts.ut2004_root = Some(ut2004_root.clone());
            let out = port_bundle_to_ut2004(bundle, &opts).expect("port CH_Krall_Cine");
            assert!(
                !out.character.animations.is_empty(),
                "UT3 KrallCine should port non-empty clips"
            );
            check_ported_output("UT3 KrallCine", "PerfKrall", &out, false, false);
            ran += 1;
        }

        // 4. UT99 (ue1/UPak.u:marine auto-rigged onto HumanFemaleA stock skeleton)
        if let Some(upak) = test_asset(env!("CARGO_MANIFEST_DIR"), "ue1/UPak.u") {
            let bundle = load_ut99_source(&upak, Some("marine"), &[], Some(&ut2004_root))
                .expect("load UPak marine");
            let mut opts = PortOptions::new("PerfMarine");
            opts.ut2004_root = Some(ut2004_root.clone());
            let out = port_bundle_to_ut2004(bundle, &opts).expect("port UPak marine");
            check_ported_output("UT99 marine", "PerfMarine", &out, false, true);
            ran += 1;
        }

        assert!(
            ran >= 1,
            "HumanFemaleA.ukx present in test-assets, expected at least 1 cross-game asset check"
        );
    });
}

#[test]
#[ignore = "requires local UT99/UC2/UT3/UT2004 installs and built release binaries"]
fn full_cross_game_parity_gate() {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let mut cmd = Command::new("python3");
    cmd.current_dir(&repo)
        .arg(repo.join("scripts/parity_gate.py"));
    if std::env::var_os("UNREALIZER_PARITY_VISUAL").is_none() {
        cmd.arg("--skip-visual");
    }
    let status = cmd.status().expect("run scripts/parity_gate.py");
    assert!(status.success(), "scripts/parity_gate.py failed: {status}");
}
