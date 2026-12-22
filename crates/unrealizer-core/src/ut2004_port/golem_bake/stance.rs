// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Stand behind the gun the way UT2004's own characters do.
//!
//! Stock turns its chest 40 to 65 degrees to the right under a gun, which puts
//! the gun beside the body and the left hand within reach. Unreal II faces it
//! square and turns the chest to its aim in the engine. So each clip gets one
//! turn, the mean angle between the two games' shoulders over that clip, and
//! Unreal II's own aim nodes share it down the spine. The lean, the bob, the
//! hips and the legs stay exactly as Unreal II has them.
use super::*;
use crate::ut2004_port::{
    motion::pawn_orient_to_local_ue2,
    pose::{dot, qnorm, qrot, Xf},
};

const UP: V3 = [0., 0., 1.];
/// Below this the body is upside down in a flip and has no left and right.
const HEAD_DOWN: f32 = -0.5;

/// How much of the way back to the front the neck turns; the head does the rest.
/// More pulls a broad chest's left shoulder into the body, less tears the skin
/// between the shoulders and the head.
const NECK_SHARE: f32 = 0.25;

/// Scale and limit in degrees of an agent's weapon aim on the lower chest, the
/// upper chest and the neck, which carries the shoulders.
pub(super) type AimShare = [[f32; 2]; 3];
/// `Sat_WeaponAim` of `ArmorAnimsAgent.gem`.
pub(super) const ARMOR_AIM: AimShare = [[0.5, 20.], [0.75, 45.], [1., 80.]];

pub(super) struct Torso {
    root: usize,
    /// Lower chest, upper chest and neck: the bones the aim turns.
    chain: [usize; 3],
    head: usize,
    hips: [usize; 2],
    shoulders: [usize; 2],
    upper_arms: [usize; 2],
}

/// Degrees the right side is behind the left.
fn yaw(across: V3) -> f32 {
    (-across[0]).atan2(across[1]).to_degrees()
}

fn turned(axis: V3, degrees: f32, q: Q) -> Q {
    let half = 0.5 * degrees.to_radians();
    let [x, y, z] = scale(axis, half.sin());
    qnorm(qmul([x, y, z, half.cos()], q))
}

/// The shortest turn that stands `up` upright.
fn righted(up: V3, v: V3) -> V3 {
    let [x, y, _] = up;
    let q = qnorm([y, -x, 0., 1. + dot(up, UP)]);
    qrot(q, v)
}

/// A turn about the pawn's vertical, in mesh space.
pub(super) fn spin(rig: &Rig<'_>, degrees: f32) -> Q {
    let up = qrot(qconj(rig.to_pawn.rot), UP);
    turned(up, degrees, [0., 0., 0., 1.])
}

impl Torso {
    pub(super) fn new(rig: &Rig<'_>) -> Result<Self> {
        let bone = |name: &str| {
            rig.bone(&format!("Bip01 {name}"))
                .ok_or_else(|| ParseError::MissingExport { name: name.into() })
        };
        Ok(Self {
            root: 0,
            chain: [bone("Spine1")?, bone("Spine2")?, bone("Neck")?],
            head: bone("Head")?,
            hips: [bone("R Thigh")?, bone("L Thigh")?],
            shoulders: [bone("R Clavicle")?, bone("L Clavicle")?],
            upper_arms: [bone("R UpperArm")?, bone("L UpperArm")?],
        })
    }

    /// Every bone this moves, but for the shoulders.
    pub(super) fn bones(&self) -> impl Iterator<Item = usize> {
        [self.root, self.head].into_iter().chain(self.chain)
    }

    pub(super) fn hips(&self, rig: &Rig<'_>, g: &[Xf]) -> f32 {
        yaw(across(rig, g, self.hips))
    }

    /// The body's own vertical, which leans and flips with its root.
    fn up(&self, rig: &Rig<'_>, g: &[Xf]) -> V3 {
        let bind = rig.bone_rot_pawn(&rig.bind_global, self.root);
        qrot(qmul(rig.bone_rot_pawn(g, self.root), qconj(bind)), UP)
    }

    /// Where the shoulders face about the body's own vertical.
    pub(super) fn facing(&self, rig: &Rig<'_>, g: &[Xf]) -> Option<f32> {
        let up = self.up(rig, g);
        (up[2] > HEAD_DOWN).then(|| yaw(righted(up, across(rig, g, self.upper_arms))))
    }

    /// Turn the whole body by `stance` and the shoulders by `turn` over it.
    pub(super) fn face(
        &self,
        rig: &Rig<'_>,
        locals: &mut Pose,
        share: &AimShare,
        stance: f32,
        turn: f32,
    ) {
        let g = fk(&rig.parents, locals);
        let head = rig.bone_rot_pawn(&g, self.head);
        let (q, t) = locals[self.root];
        let spin = spin(rig, stance);
        locals[self.root] = (qnorm(qmul(spin, q)), qrot(spin, t));

        let was = fk(&rig.parents, locals);
        let up = self.up(rig, &was);
        for (&bone, [part, limit]) in self.chain.iter().zip(share) {
            let g = fk(&rig.parents, locals);
            let by = (turn * part).clamp(-limit, *limit);
            let w = turned(up, by, rig.bone_rot_pawn(&was, bone));
            locals[bone].0 = pawn_orient_to_local_ue2(rig, &g, bone, w);
        }
        // The neck and head turn back. The arms hang off the neck, so the
        // shoulders are held where the chest has them.
        let was = fk(&rig.parents, locals);
        let neck = self.chain[2];
        let w = turned(
            up,
            -NECK_SHARE * (turn + stance),
            rig.bone_rot_pawn(&was, neck),
        );
        locals[neck].0 = pawn_orient_to_local_ue2(rig, &was, neck, w);
        for bone in self.shoulders {
            let g = fk(&rig.parents, locals);
            let w = rig.bone_rot_pawn(&was, bone);
            locals[bone].0 = pawn_orient_to_local_ue2(rig, &g, bone, w);
        }
        let g = fk(&rig.parents, locals);
        locals[self.head].0 = pawn_orient_to_local_ue2(rig, &g, self.head, head);
    }
}

/// From the second bone to the first.
fn across(rig: &Rig<'_>, g: &[Xf], [right, left]: [usize; 2]) -> V3 {
    sub(rig.bone_pawn(g, right), rig.bone_pawn(g, left))
}

/// The mean of some angles, the short way round.
pub(super) fn mean_angle(degrees: impl Iterator<Item = f32>) -> f32 {
    let [x, y] = degrees.fold([0., 0.], |[x, y], d| {
        let (sin, cos) = d.to_radians().sin_cos();
        [x + cos, y + sin]
    });
    y.atan2(x).to_degrees()
}
