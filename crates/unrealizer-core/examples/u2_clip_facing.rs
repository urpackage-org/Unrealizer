// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

//! Debug: per-clip body facing of an Unreal II character as loaded
//! (before any port fix-ups). `u2_clip_facing <Body.gem> <Blueprint|-> <Anims.gem> [filter]`
use std::path::PathBuf;
use unrealizer_core::ut2004_port::{load_unreal2_source, Rig};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let asset = (a[2] != "-").then(|| a[2].as_str());
    let b = load_unreal2_source(&PathBuf::from(&a[1]), asset, &[PathBuf::from(&a[3])]).unwrap();
    let ch = &b.closure.character;
    let rig = Rig::new(&ch.mesh);
    let names: Vec<String> = ch
        .mesh
        .skeleton
        .bones
        .iter()
        .map(|b| b.name.to_ascii_lowercase())
        .collect();
    let find = |n: &str| names.iter().position(|x| x.ends_with(n));
    println!("bones {:?}", names);
    let (lt, rt) = (
        find(" l thigh").or(find(" lupperarm")).unwrap(),
        find(" r thigh").or(find(" rupperarm")).unwrap(),
    );
    let (lc, rc) = (
        find(" l clavicle").or(find(" lclavicle")),
        find(" r clavicle").or(find(" rclavicle")),
    );
    let filt = a.get(4).map(|s| s.to_ascii_lowercase());
    for seq in &ch.animations {
        if let Some(f) = &filt {
            if !f
                .split(',')
                .any(|p| seq.name.to_ascii_lowercase().contains(p))
            {
                continue;
            }
        }
        let n = seq.num_frames.max(1);
        let yaw = |l: usize, r: usize| {
            let (mut sx, mut sy) = (0.0f32, 0.0f32);
            for f in 0..n {
                let g = rig.globals_at(Some(seq), f as f32);
                let (pl, pr) = (rig.bone_pawn(&g, l), rig.bone_pawn(&g, r));
                // left minus right, rotated a quarter turn: forward.
                let (dx, dy) = (pl[0] - pr[0], pl[1] - pr[1]);
                let h = dx.hypot(dy).max(1e-6);
                sx += -dy / h;
                sy += dx / h;
            }
            sy.atan2(sx).to_degrees()
        };
        let tracked: Vec<usize> = seq
            .tracks
            .iter()
            .map(|t| t.bone)
            .filter(|b| *b < 3)
            .collect();
        let g0 = rig.globals_at(Some(seq), 0.0);
        let g1 = rig.globals_at(Some(seq), (n - 1) as f32);
        let (p0, p1) = (rig.bone_pawn(&g0, 0), rig.bone_pawn(&g1, 0));
        println!(
            "{:34} {:3}f @{:5.1} hips {:+5.0} shoulders {:+5.0} root-tracks {:?} root0 [{:.0},{:.0},{:.0}] travel [{:.0},{:.0}]",
            seq.name,
            n,
            seq.rate,
            yaw(lt, rt),
            lc.zip(rc).map_or(f32::NAN, |(l, r)| yaw(l, r)),
            tracked,
            p0[0], p0[1], p0[2],
            p1[0] - p0[0], p1[1] - p0[1],
        );
    }
}
