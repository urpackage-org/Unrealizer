// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! A new leaf follows the original hand. Never move authored handpoint tracks.
use super::*;
use crate::ir::IrBone;
use crate::ut2004_port::{
    adapters::AttachTag,
    pose::{len, normalize, qrot},
};

pub(crate) fn palm_socket(ch: &mut IrCharacter, tags: &mut Vec<AttachTag>) -> Result<()> {
    let rig = Rig::new(&ch.mesh);
    let hand = rig
        .bone("Bip01 R Hand")
        .ok_or_else(|| ParseError::MissingExport {
            name: "Bip01 R Hand".into(),
        })?;
    let authored = rig
        .bone("Bone_weapon")
        .filter(|&i| rig.parents[i] == hand as i32);
    let socket = rig.bone("ut_righthand");
    let fallback = socket
        .or(authored)
        .map(|i| rig.bind_local[i].1)
        .unwrap_or_default();
    let offset = palm_center(&rig, hand, fallback);
    if let Some(i) = socket {
        ch.skeleton.bones[i].bind_translation = offset;
    } else {
        // Without stock (or if the archetype lacks Bone_weapon), preserve
        // the authored handpoint basis and still emit the gameplay alias.
        let mut bone = IrBone::new("ut_righthand", hand as i32);
        bone.bind_translation = offset;
        if let Some(i) = authored {
            bone.bind_rotation = rig.bind_local[i].0;
        }
        ch.skeleton.add_bone(bone);
    }
    if !tags.iter().any(|t| t.tag.eq_ignore_ascii_case("righthand")) {
        tags.push(AttachTag {
            tag: "righthand".into(),
            bone: "ut_righthand".into(),
            rot: Some((128, 64, 64)),
        });
    }
    ch.sync_mesh_skeleton();
    Ok(())
}

// Palm centroid from 05c784d, expressed in the current standard-quaternion IR.
fn palm_center(rig: &Rig<'_>, hand: usize, fallback: V3) -> V3 {
    let mut depth = vec![0; rig.parents.len()];
    depth[hand] = 1;
    let mut fingers = Vec::new();
    for (i, b) in rig.mesh.skeleton.bones.iter().enumerate() {
        if b.parent < 0 || !(1..=2).contains(&depth[b.parent as usize]) {
            continue;
        }
        let name = b.name.to_ascii_lowercase();
        if [
            "nub",
            "weapon",
            "attach",
            "socket",
            "blade",
            "handpoint",
            "ut_righthand",
        ]
        .iter()
        .any(|s| name.contains(s))
        {
            continue;
        }
        depth[i] = depth[b.parent as usize] + 1;
        if b.parent == hand as i32
            && name.contains("finger")
            && !name.ends_with("finger0")
            && len(b.bind_translation) > 0.001
        {
            fingers.push((
                name.ends_with("finger1") || name.ends_with("finger2"),
                b.bind_translation,
            ));
        }
    }
    let mut sum = glam::DVec3::ZERO;
    let mut total = 0.;
    let mut count = 0;
    for v in &rig.mesh.vertices {
        let w: f32 = v
            .influences
            .iter()
            .filter(|inf| {
                depth.get(inf.bone as usize).is_some_and(|&d| d > 0) && inf.weight.is_finite()
            })
            .map(|inf| inf.weight)
            .sum();
        if w >= 0.25 && v.position.iter().all(|p| p.is_finite()) {
            sum += glam::DVec3::from_array(v.position.map(f64::from)) * f64::from(w);
            total += f64::from(w);
            count += 1;
        }
    }
    if count >= 4 {
        let local = rig.bind_global[hand]
            .inverse()
            .apply((sum / total).as_vec3().to_array());
        if len(local) <= 14. {
            return local;
        }
    }
    if !fingers.is_empty() {
        if fingers.iter().any(|f| f.0) {
            fingers.retain(|f| f.0);
        }
        return scale(
            fingers.iter().fold([0.; 3], |s, f| add(s, f.1)),
            0.55 / fingers.len() as f32,
        );
    }
    let (q, t) = rig.bind_local[hand];
    let dir = normalize(qrot(qconj(q), t))
        .or_else(|| normalize(fallback))
        .unwrap_or_default();
    scale(dir, (0.45 * len(fallback)).min(2.5))
}
