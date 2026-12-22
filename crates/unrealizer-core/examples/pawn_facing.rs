// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

//! Debug: where the hips and shoulders of a compiled UT2004 character point
//! in pawn space (0 = straight ahead, + = turned right), per clip, mean over
//! the clip. `pawn_facing <pkg.u|ukx> <mesh> [clips,..]`
use std::path::PathBuf;
use unrealizer_core::ut2004_port::{load_ue2_port_source, Rig};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let b =
        load_ue2_port_source(&PathBuf::from(&a[1]), None, Some(&a[2]), None, true, &[]).unwrap();
    let ch = &b.closure.character;
    let rig = Rig::new(&ch.mesh);
    let names: Vec<String> = ch
        .mesh
        .skeleton
        .bones
        .iter()
        .map(|b| b.name.to_ascii_lowercase())
        .collect();
    let find = |c: &[&str]| c.iter().find_map(|n| names.iter().position(|x| x == n));
    let lt = find(&["bip01 l thigh", "lthigh"]).unwrap();
    let rt = find(&["bip01 r thigh", "rthigh"]).unwrap();
    let ls = find(&["bip01 l upperarm", "lshoulder"]).unwrap();
    let rs = find(&["bip01 r upperarm", "rshoulder"]).unwrap();
    let want = a
        .get(3)
        .cloned()
        .unwrap_or("Idle_Rifle,Idle_Rest,RunF,RunB,RunL,RunR,WalkF,CrouchF,TurnL".into());
    println!("placement {:?}", ch.mesh.legacy_placement);
    for w in want.split(',') {
        let Some(seq) = ch
            .animations
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(w))
        else {
            println!("{w:12} -");
            continue;
        };
        let n = seq.num_frames.max(1);
        let yaw = |l: usize, r: usize| {
            let (mut sx, mut sy) = (0f32, 0f32);
            for f in 0..n {
                let g = rig.globals_at(Some(seq), f as f32);
                let (pl, pr) = (rig.bone_pawn(&g, l), rig.bone_pawn(&g, r));
                let (dx, dy) = (pr[0] - pl[0], pr[1] - pl[1]);
                let h = (dx * dx + dy * dy).sqrt().max(1e-6);
                // right minus left turned a quarter back is forward: fwd = (dy, -dx)... in Unreal (X fwd, Y right): right = +Y, so fwd = (dy, -dx)
                sx += dy / h;
                sy += -dx / h;
            }
            sy.atan2(sx).to_degrees()
        };
        println!(
            "{w:12} {n:3}f hips {:+5.0} shoulders {:+5.0}",
            yaw(lt, rt),
            yaw(ls, rs)
        );
    }
}
