// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

//! Debug: hands, elbows, shoulders, head of a compiled UT2004 character in
//! pawn space (X ahead, Y right, Z up), relative to the shoulder mid-point,
//! divided by body height x100. `pawn_hands <pkg> <mesh> [clip] [frame]`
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
    let find = |n: &str| names.iter().position(|x| x == n);
    let clip = a.get(3).cloned().unwrap_or("Idle_Rifle".into());
    let fr: f32 = a.get(4).and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let seq = ch
        .animations
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(&clip))
        .expect("clip");
    let g = rig.globals_at(Some(seq), fr);
    let p = |n: &str| find(n).map(|i| rig.bone_pawn(&g, i));
    let (Some(ls), Some(rs)) = (p("bip01 l upperarm"), p("bip01 r upperarm")) else {
        panic!("no upper arms")
    };
    let mid = [
        (ls[0] + rs[0]) / 2.0,
        (ls[1] + rs[1]) / 2.0,
        (ls[2] + rs[2]) / 2.0,
    ];
    let (lf, rf, hd) = (
        p("bip01 l foot").unwrap(),
        p("bip01 r foot").unwrap(),
        p("bip01 head").unwrap(),
    );
    let h = hd[2] - (lf[2] + rf[2]) / 2.0;
    for n in [
        "bip01 head",
        "bip01 pelvis",
        "bip01 l upperarm",
        "bip01 r upperarm",
        "bip01 l forearm",
        "bip01 r forearm",
        "bip01 l hand",
        "bip01 r hand",
    ] {
        if let Some(v) = p(n) {
            println!(
                "{n:18} {:+6.1} {:+6.1} {:+6.1}",
                (v[0] - mid[0]) / h * 100.0,
                (v[1] - mid[1]) / h * 100.0,
                (v[2] - mid[2]) / h * 100.0
            );
        }
    }
}
