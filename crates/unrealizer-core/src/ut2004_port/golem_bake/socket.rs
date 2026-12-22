// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Hang UT2004's third-person gun where Unreal II hangs its own.
//!
//! Golem mounts weapons on `handpointR02` (+Y barrel, +Z up, -X right) and
//! animates that bone apart from the hand. The socket is a new leaf under it,
//! so the authored aim survives in every clip. UT2004's guns have their own
//! origins, so the leaf's offset is fitted to the fingers in `Idle_Rifle`.
use super::*;
use crate::ir::IrBone;
use crate::ut2004_port::{
    adapters::AttachTag,
    pose::{len, qrot},
};

/// Stock assault rifle in pawn units, as (forward, right, up) from the
/// socket: RelativeLocation (-20,-5,0) is scaled by the pawn mesh, the gun
/// mesh by its own DrawScale 0.3.
const RIFLE_OFFSET: V3 = [20., -5., 0.];
const RIFLE_GRIP: V3 = [-5.4, 0., -0.9];
const RIFLE_FOREGRIP: V3 = [10.8, 0., -1.92];
/// Beyond this the left hand is not holding the gun (Skaarj aim one-handed).
const TWO_HANDED_UU: f32 = 8.;

fn lerp(a: V3, b: V3) -> V3 {
    scale(add(a, b), 0.5)
}

pub(crate) fn weapon_socket(ch: &mut IrCharacter, tags: &mut Vec<AttachTag>) -> Result<()> {
    let rig = Rig::new(&ch.mesh);
    let missing = |name: &str| ParseError::MissingExport { name: name.into() };
    let hand = rig
        .bone("Bip01 R Hand")
        .ok_or_else(|| missing("Bip01 R Hand"))?;
    let idle = ch
        .animations
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case("Idle_Rifle"))
        .ok_or_else(|| missing("Idle_Rifle"))?;
    let pose = rig.globals_at(Some(idle), 0.);
    let at = |names: &[&str]| rig.bone_any(names).map(|i| rig.bone_pawn(&pose, i));

    let mount = rig.bone("handpointR02");
    let parent = mount.unwrap_or(hand);
    let parent_rot = rig.bone_rot_pawn(&pose, parent);
    // Without a handpoint the gun lies level in the aiming pose.
    let axis = |i: usize| match mount {
        Some(_) => qrot(parent_rot, [[0., 1., 0.], [-1., 0., 0.], [0., 0., 1.]][i]),
        None => [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]][i],
    };
    let (forward, right, up) = (axis(0), axis(1), axis(2));
    let gun = |p: V3| {
        add(
            add(scale(forward, p[0]), scale(right, p[1])),
            scale(up, p[2]),
        )
    };
    let s = rig.to_pawn.scale[0];
    let from_socket = |marker: V3| gun(add(scale(RIFLE_OFFSET, s), marker));

    // The grip sits between the thumb and middle finger.
    let thumb = at(&["Bip01 R Finger02", "Bip01 R Finger01"]);
    let middle = at(&["Bip01 R Finger22", "Bip01 R Finger21"]);
    let grip = match (thumb, middle) {
        (Some(a), Some(b)) => lerp(a, b),
        _ => rig.bone_pawn(&pose, parent),
    };
    let mut origin = sub(grip, from_socket(RIFLE_GRIP));
    if let Some(left) = at(&["Bip01 L Finger21"]) {
        let miss = sub(left, add(origin, from_socket(RIFLE_FOREGRIP)));
        if len(miss) < TWO_HANDED_UU {
            // Share what is left between both hands.
            origin = add(origin, scale(miss, 0.5));
        }
    }

    // The stock alias turns socket -Z into the barrel and +Y into up.
    let basis = glam::Mat3::from_cols(
        scale(right, -1.).into(),
        up.into(),
        scale(forward, -1.).into(),
    );
    let unturn = qconj(parent_rot);
    let rotation = qmul(unturn, glam::Quat::from_mat3(&basis).normalize().to_array());
    let translation = scale(
        qrot(unturn, sub(origin, rig.bone_pawn(&pose, parent))),
        1. / s,
    );

    let i = rig.bone("ut_righthand").unwrap_or_else(|| {
        ch.skeleton
            .add_bone(IrBone::new("ut_righthand", parent as i32))
    });
    let bone = &mut ch.skeleton.bones[i];
    bone.parent = parent as i32;
    bone.bind_rotation = rotation;
    bone.bind_translation = translation;
    tags.retain(|t| !t.tag.eq_ignore_ascii_case("righthand"));
    tags.push(AttachTag {
        tag: "righthand".into(),
        bone: "ut_righthand".into(),
        rot: Some((128, 64, 64)),
    });
    ch.sync_mesh_skeleton();
    Ok(())
}
