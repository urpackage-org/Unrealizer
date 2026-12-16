// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Remove the fire-channel root from the leg chains. Evaluate the actual
//! rounded f32 output in f64 so FK roundoff doesn't dominate the audit.

use glam::{DQuat, DVec3};
use serde::Serialize;

use crate::error::{ParseError, Result};
use crate::ir::{IrAnimSequence, IrBoneTrack, IrSkeleton};
use crate::ut2004_port::pose::{Q, V3};

#[derive(Default, Serialize)]
pub(super) struct Audit {
    frames_checked: usize,
    max_world_delta_uu: f64,
    max_world_delta_deg: f64,
}

#[derive(Clone, Copy)]
struct Transform(DQuat, DVec3);

impl Transform {
    fn new((q, t): (Q, V3)) -> Self {
        Self(
            DQuat::from_array(q.map(f64::from)).normalize(),
            DVec3::from_array(t.map(f64::from)),
        )
    }

    fn compose(self, child: Self) -> Self {
        Self(self.0 * child.0, self.1 + self.0 * child.1)
    }
}

fn world(parents: &[i32], locals: &[(Q, V3)]) -> Vec<Transform> {
    let mut out: Vec<Transform> = Vec::with_capacity(locals.len());
    for (&p, &local) in parents.iter().zip(locals) {
        let x = Transform::new(local);
        out.push(if p < 0 { x } else { out[p as usize].compose(x) });
    }
    out
}

// No mesh access: vertex indices, weights and geometry cannot change.
pub(super) fn reparent(skeleton: &mut IrSkeleton, anims: &mut [IrAnimSequence]) -> Result<Audit> {
    let index = |part: &str| {
        let name = format!("Bip01 {part}");
        skeleton
            .bones
            .iter()
            .position(|b| b.name.eq_ignore_ascii_case(&name))
            .ok_or(ParseError::MissingExport { name })
    };
    let pelvis = index("Pelvis")?;
    let spine = index("Spine")?;
    let thighs = [index("L Thigh")?, index("R Thigh")?];
    let parents: Vec<_> = skeleton.bones.iter().map(|b| b.parent).collect();
    if parents.iter().enumerate().any(|(i, &p)| p >= i as i32)
        || parents[spine] != pelvis as i32
        || thighs
            .iter()
            .any(|&i| parents[i] != spine as i32 && parents[i] != pelvis as i32)
    {
        return Err(ParseError::Unsupported(
            "unexpected Golem leg hierarchy".into(),
        ));
    }
    if skeleton.bones.iter().any(|b| b.bind_scale != [1.; 3])
        || anims
            .iter()
            .flat_map(|s| &s.tracks)
            .any(|t| !t.scales.is_empty())
    {
        return Err(ParseError::Unsupported(
            "ActorX cannot preserve scaled Golem bones".into(),
        ));
    }
    let mut new_parents = parents.clone();
    let moved: Vec<_> = thighs
        .into_iter()
        .filter(|&i| parents[i] == spine as i32)
        .collect();
    for &i in &moved {
        new_parents[i] = pelvis as i32;
    }

    let mut audit = Audit::default();
    let mut convert = |locals: &mut [(Q, V3)]| -> Result<()> {
        let before = world(&parents, locals);
        for &i in &moved {
            // The removed path is exactly one edge, so this is equivalent
            // to inverse(world_pelvis) * world_thigh with no cancellation.
            let Transform(q, t) = Transform::new(locals[spine]).compose(Transform::new(locals[i]));
            locals[i] = (q.as_quat().to_array(), t.as_vec3().to_array());
        }
        let after = world(&new_parents, locals);
        for (a, b) in before.iter().zip(after) {
            let distance = a.1.distance(b.1);
            let angle = a.0.angle_between(b.0).to_degrees();
            if !(distance < 1e-4 && angle < 0.01) {
                return Err(ParseError::Unsupported(format!(
                    "Golem reparent changed world pose by {distance} UU, {angle} degrees"
                )));
            }
            audit.max_world_delta_uu = audit.max_world_delta_uu.max(distance);
            audit.max_world_delta_deg = audit.max_world_delta_deg.max(angle);
        }
        audit.frames_checked += 1;
        Ok(())
    };

    let bind: Vec<_> = skeleton
        .bones
        .iter()
        .map(|b| (b.bind_rotation, b.bind_translation))
        .collect();
    let mut locals = bind.clone();
    convert(&mut locals)?;
    for &i in &moved {
        let b = &mut skeleton.bones[i];
        b.parent = pelvis as i32;
        (b.bind_rotation, b.bind_translation) = locals[i];
    }
    // Golem and baked tracks are dense per populated channel. An absent
    // channel always takes the *old* bind value, even on unkeyed thighs.
    for seq in anims {
        let mut tracks: Vec<_> = moved.iter().copied().map(IrBoneTrack::new).collect();
        for f in 0..seq.num_frames as usize {
            locals.copy_from_slice(&bind);
            for tr in &seq.tracks {
                if let Some(q) = tr.rotations.get(f).or_else(|| tr.rotations.last()) {
                    locals[tr.bone].0 = *q;
                }
                if let Some(t) = tr.translations.get(f).or_else(|| tr.translations.last()) {
                    locals[tr.bone].1 = *t;
                }
            }
            convert(&mut locals)?;
            for tr in &mut tracks {
                tr.times.push(f as f32 / seq.rate);
                tr.rotations.push(locals[tr.bone].0);
                tr.translations.push(locals[tr.bone].1);
            }
        }
        seq.tracks.retain(|tr| !moved.contains(&tr.bone));
        seq.tracks.extend(tracks);
    }
    // The adapter renamed the bones in place. Rebuild the IR name index.
    let mut indexed = IrSkeleton::new();
    for bone in skeleton.bones.drain(..) {
        indexed.add_bone(bone);
    }
    *skeleton = indexed;
    Ok(audit)
}
