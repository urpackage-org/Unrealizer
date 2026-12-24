// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Reference poses that disagree with the character's own animations.
//!
//! Some UE3 characters were exported with the mesh in one up-axis and the
//! animations in another: the root's children are bound a whole quarter turn
//! away from where every animation keys them, so the reference pose lies on
//! its back while any animation stands the body up. The engine never shows
//! that reference pose (the animation tree always drives those bones), but a
//! viewer or an export does.
//!
//! [`align_rest_pose_to_animations`] re-binds such a character: the quarter
//! turn the animations agree on is applied to the top-level bones, and the
//! vertices follow, so the rest pose stands like the animated one. Animations
//! key those bones absolutely and are left untouched.

use crate::convert::vertex_to_skeletal::procrustes::{mat3_to_quat, Mat3};
use crate::ir::math::{compose, mat4_inverse, mat4_mul, IDENTITY};
use crate::ir::IrCharacter;

type Quat = [f32; 4];

/// Share of animations that must start near the average start pose.
const AGREE: f32 = 0.75;
/// `cos(30 deg)`: a first key within 60 degrees of the average counts as near.
const NEAR_MEAN: f32 = 0.866;
/// `cos(15 deg)`: the average must sit within 30 degrees of a whole quarter
/// turn from the bind rotation.
const NEAR_TURN: f32 = 0.9659;

fn q_mul(a: Quat, b: Quat) -> Quat {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

fn q_conj(q: Quat) -> Quat {
    [-q[0], -q[1], -q[2], q[3]]
}

fn q_norm(q: Quat) -> Quat {
    let l = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if l > 1e-8 {
        [q[0] / l, q[1] / l, q[2] / l, q[3] / l]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

fn q_dot(a: Quat, b: Quat) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

fn q_rotate(q: Quat, v: [f32; 3]) -> [f32; 3] {
    let p = q_mul(q_mul(q, [v[0], v[1], v[2], 0.0]), q_conj(q));
    [p[0], p[1], p[2]]
}

/// The nearest of the 24 whole quarter-turn rotations.
fn snap_quarter_turn(q: Quat) -> Quat {
    let q = q_norm(q);
    let mut order = [0usize, 1, 2, 3];
    order.sort_by(|&a, &b| q[b].abs().total_cmp(&q[a].abs()));
    let mut best = ([0.0, 0.0, 0.0, 1.0], -1.0f32);
    for n in [1usize, 2, 4] {
        let mut c = [0.0f32; 4];
        for &i in &order[..n] {
            c[i] = q[i].signum() / (n as f32).sqrt();
        }
        let d = q_dot(q, c).abs();
        if d > best.1 {
            best = (c, d);
        }
    }
    best.0
}

/// Average of a set of rotations (sign-aligned sum, two passes).
fn mean_rotation(keys: &[Quat]) -> Option<Quat> {
    let mut mean = *keys.first()?;
    for _ in 0..2 {
        let mut sum = [0.0f32; 4];
        for k in keys {
            let sign = if q_dot(*k, mean) < 0.0 { -1.0 } else { 1.0 };
            for c in 0..4 {
                sum[c] += sign * k[c];
            }
        }
        mean = q_norm(sum);
    }
    Some(mean)
}

fn is_identity(q: Quat) -> bool {
    q[3].abs() > 0.999
}

/// Turns the root bone and its children by a whole quarter turn when that is
/// how far their bind rotation sits from where the animations start on
/// average (and most animations start near that average).
/// Returns the names of the bones that were turned (empty: nothing changed).
pub fn align_rest_pose_to_animations(character: &mut IrCharacter) -> Vec<String> {
    let bones = &character.skeleton.bones;
    if bones.is_empty() || character.animations.is_empty() {
        return Vec::new();
    }
    // Bones that carry skin, themselves or through a descendant: only those
    // shape the rest pose (IK and attachment helper bones do not).
    let mut skinned = vec![false; bones.len()];
    for w in character.mesh.vertices.iter().flat_map(|v| &v.influences) {
        if let Some(s) = skinned.get_mut(w.bone as usize) {
            *s = true;
        }
    }
    for i in (1..bones.len()).rev() {
        if let Some(p) = usize::try_from(bones[i].parent).ok().filter(|&p| p < i) {
            skinned[p] |= skinned[i];
        }
    }
    let mut turns: Vec<(usize, Quat)> = Vec::new();
    for (i, bone) in bones.iter().enumerate() {
        if !(i == 0 || bone.parent == 0) || !skinned[i] {
            continue;
        }
        let bind = q_norm(bone.bind_rotation);
        let keys: Vec<Quat> = character
            .animations
            .iter()
            .filter_map(|anim| {
                let track = anim.tracks.iter().find(|t| t.bone == i)?;
                Some(q_norm(*track.rotations.first()?))
            })
            .collect();
        let Some(mean) = mean_rotation(&keys) else {
            continue;
        };
        let near = keys
            .iter()
            .filter(|k| q_dot(**k, mean).abs() >= NEAR_MEAN)
            .count();
        let delta = q_mul(mean, q_conj(bind));
        let turn = snap_quarter_turn(delta);
        if !is_identity(turn)
            && q_dot(turn, delta).abs() >= NEAR_TURN
            && near as f32 >= AGREE * keys.len() as f32
        {
            turns.push((i, turn));
        }
    }
    if turns.is_empty() {
        return Vec::new();
    }

    let old_global = global_bind(character);
    let mut names = Vec::new();
    for &(i, turn) in &turns {
        let bone = &mut character.skeleton.bones[i];
        let bind = q_norm(bone.bind_rotation);
        bone.bind_rotation = q_norm(q_mul(turn, bind));
        bone.bind_translation = q_rotate(turn, bone.bind_translation);
        names.push(bone.name.clone());
    }
    let new_global = global_bind(character);
    let moved: Vec<(Quat, Quat)> = old_global
        .iter()
        .zip(&new_global)
        .map(|(old, new)| dual_quat(&mat4_mul(*new, mat4_inverse(*old))))
        .collect();
    for v in &mut character.mesh.vertices {
        let total: f32 = v.influences.iter().map(|w| w.weight).sum();
        if total <= 0.0 {
            continue;
        }
        // Dual-quaternion blend: averaging the matrices would shrink vertices
        // shared between bones that turned differently. Anchor the hemisphere
        // to the highest-weight influence (breaking ties by bone index) so
        // influence ordering never changes the blended rotation.
        let anchor_q = v
            .influences
            .iter()
            .filter_map(|w| {
                moved
                    .get(w.bone as usize)
                    .map(|&(q, _)| (w.weight, w.bone, q))
            })
            .max_by(|a, b| a.0.total_cmp(&b.0).then_with(|| b.1.cmp(&a.1)))
            .map(|(_, _, q)| q);
        let Some(anchor_q) = anchor_q else {
            continue;
        };
        let (mut real, mut dual) = ([0.0f32; 4], [0.0f32; 4]);
        for w in &v.influences {
            let Some(&(q, d)) = moved.get(w.bone as usize) else {
                continue;
            };
            let sign = if q_dot(q, anchor_q) < 0.0 { -1.0 } else { 1.0 };
            let k = sign * w.weight / total;
            for c in 0..4 {
                real[c] += k * q[c];
                dual[c] += k * d[c];
            }
        }
        let len = q_dot(real, real).sqrt();
        if len <= 1e-6 {
            continue;
        }
        let real = real.map(|c| c / len);
        let shift = q_mul(dual.map(|c| c / len), q_conj(real));
        let p = q_rotate(real, v.position);
        v.position = [0, 1, 2].map(|k| p[k] + 2.0 * shift[k]);
        let n = q_rotate(real, v.normal);
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if len > 1e-6 {
            v.normal = n.map(|c| c / len);
        }
    }
    character.sync_mesh_skeleton();
    names
}

/// A column-major rigid transform as a dual quaternion `(real, dual)`.
fn dual_quat(m: &[f32; 16]) -> (Quat, Quat) {
    // Any scale left in the axes is divided out.
    let len: [f32; 3] = [0, 1, 2].map(|c| {
        let axis = [m[c * 4], m[c * 4 + 1], m[c * 4 + 2]];
        (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2])
            .sqrt()
            .max(1e-8)
    });
    let rows: Mat3 = [0, 1, 2].map(|r| [0, 1, 2].map(|c| m[c * 4 + r] / len[c]));
    let real = q_norm(mat3_to_quat(&rows));
    let dual = q_mul([m[12], m[13], m[14], 0.0], real).map(|c| 0.5 * c);
    (real, dual)
}

/// Global bind matrices from the plain local rotations.
fn global_bind(character: &IrCharacter) -> Vec<[f32; 16]> {
    let bones = &character.skeleton.bones;
    let mut global = vec![IDENTITY; bones.len()];
    for (i, b) in bones.iter().enumerate() {
        let local = compose(b.bind_translation, q_norm(b.bind_rotation), b.bind_scale);
        global[i] = match usize::try_from(b.parent) {
            Ok(p) if p < i => mat4_mul(global[p], local),
            _ => local,
        };
    }
    global
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::mesh::{IrInfluence, IrVertex};
    use crate::ir::skeleton::IrBone;
    use crate::ir::{IrAnimSequence, IrBoneTrack};

    const H: f32 = std::f32::consts::FRAC_1_SQRT_2;

    /// Root, a hips bone bound lying (a quarter turn about X off) and a spine.
    fn lying_character(anim_hips: &[Quat]) -> IrCharacter {
        let mut c = IrCharacter::new("Body");
        let mut root = IrBone::new("Root", -1);
        root.bind_rotation = [0.0, 0.0, 0.0, 1.0];
        let mut hips = IrBone::new("Hips", 0);
        // Standard local rotation is +90 deg about X.
        hips.bind_rotation = [H, 0.0, 0.0, H];
        hips.bind_translation = [0.0, 50.0, 0.0];
        let mut spine = IrBone::new("Spine", 1);
        spine.bind_translation = [0.0, 0.0, 10.0];
        for b in [root, hips, spine] {
            c.skeleton.add_bone(b);
        }
        // A vertex on the spine bone, which sits at (0, 40, 0) in mesh space.
        let mut v = IrVertex::new([0.0, 40.0, 0.0], [0.0, 0.0]);
        v.normal = [0.0, -1.0, 0.0];
        v.influences.push(IrInfluence {
            bone: 2,
            weight: 1.0,
        });
        c.mesh.vertices.push(v);
        for (k, q) in anim_hips.iter().enumerate() {
            let mut a = IrAnimSequence::new(format!("A{k}"));
            let mut t = IrBoneTrack::new(1);
            t.times.push(0.0);
            t.rotations.push(*q);
            t.translations.push([0.0, 0.0, 50.0]);
            a.tracks.push(t);
            c.animations.push(a);
        }
        c.sync_mesh_skeleton();
        c
    }

    #[test]
    fn quarter_turn_all_animations_agree_on_is_applied() {
        // Every animation keys the hips unrotated (a quarter turn from bind),
        // one of them a few degrees off.
        let tilt = q_norm([0.05, 0.02, 0.0, 1.0]);
        let mut c = lying_character(&[[0.0, 0.0, 0.0, 1.0], tilt, [0.0, 0.0, 0.0, 1.0]]);
        let turned = align_rest_pose_to_animations(&mut c);
        assert_eq!(turned, ["Hips"]);
        let hips = &c.skeleton.bones[1];
        assert!(hips.bind_rotation[3].abs() > 0.999, "{hips:?}");
        // Translation turned with it: (0, 50, 0) -> (0, 0, -50).
        assert!((hips.bind_translation[2] + 50.0).abs() < 1e-3, "{hips:?}");
        // The vertex followed its bone: spine is now 10 above the hips.
        let v = &c.mesh.vertices[0];
        assert!((v.position[2] + 40.0).abs() < 1e-3, "{v:?}");
        assert!((v.normal[2] - 1.0).abs() < 1e-3, "{v:?}");
        assert_eq!(c.mesh.skeleton, c.skeleton);
        // A second pass finds nothing left to turn.
        assert!(align_rest_pose_to_animations(&mut c).is_empty());
    }

    #[test]
    fn vertex_shared_with_an_unturned_bone_does_not_shrink() {
        let mut c = lying_character(&[[0.0, 0.0, 0.0, 1.0]]);
        let influences = &mut c.mesh.vertices[0].influences;
        influences[0].weight = 0.5;
        influences.push(IrInfluence {
            bone: 0,
            weight: 0.5,
        });
        assert_eq!(align_rest_pose_to_animations(&mut c), ["Hips"]);
        // Halfway between unmoved and turned: 45 degrees, same radius.
        let p = c.mesh.vertices[0].position;
        assert!((p[1] - 40.0 * H).abs() < 1e-3, "{p:?}");
        assert!((p[2] + 40.0 * H).abs() < 1e-3, "{p:?}");
    }

    #[test]
    fn poses_near_bind_or_in_disagreement_change_nothing() {
        // Animations start near the bind rotation.
        let near = q_norm([H - 0.1, 0.05, 0.0, H]);
        let mut c = lying_character(&[[H, 0.0, 0.0, H], near]);
        let before = c.clone();
        assert!(align_rest_pose_to_animations(&mut c).is_empty());
        assert_eq!(c, before);
        // Half the animations a quarter turn off, half not: no agreement.
        let mut c = lying_character(&[[0.0, 0.0, 0.0, 1.0], [H, 0.0, 0.0, H]]);
        let before = c.clone();
        assert!(align_rest_pose_to_animations(&mut c).is_empty());
        assert_eq!(c, before);
        // No animations at all.
        let mut c = lying_character(&[]);
        assert!(align_rest_pose_to_animations(&mut c).is_empty());
    }
}
