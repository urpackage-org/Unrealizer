// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Shared cross-engine mathematical precision retargeting core (UE1–UE5).
//!
//! Built on top of [`crate::convert::vertex_to_skeletal`] primitives and
//! [`crate::mixer::rig`] canonical landmarks to support:
//! - Unified convention detection & lossless [`SkeletonConvention`] conversion
//!   ([`convention`])
//! - Cross-engine canonical classification, twist/roll metadata, and
//!   L/R-hemisphere-guarded bone collapse ([`collapse`])
//! - Mode B1 bind-pose mesh re-skinning with seam welding and N->K weight
//!   folding ([`rebind`])
//! - Mode B2 constant-bone-length pinned-joint motion retargeting, axial roll
//!   distribution, and universal Horn weapon-grip solving ([`motion_fit`])
//! - Unified quantitative precision verification ([`gate`])

pub mod collapse;
pub mod convention;
pub mod gate;
pub mod motion_fit;
pub mod rebind;

pub use collapse::{build_collapse_map, classify_body_side, BodySide, BoneCollapseMap, TwistRole};
pub use convention::{
    convert_skeleton_to_legacy_unreal, detect_convention, eval_world_bind_transforms,
    eval_world_frame_transforms, local_to_stored_quat, stored_to_local_quat, SkeletonConvention,
};
pub use gate::{
    evaluate_precision_port, evaluate_precision_port_with_options, PrecisionGateOptions,
    PrecisionPortReport,
};
pub use motion_fit::{
    retarget_animation_precision, solve_two_bone_limb_ik, solve_weapon_grip_basis, MotionFitOptions,
};
pub use rebind::{
    rebind_mesh_to_skeleton, rebind_mesh_with_conventions, sanitize_mesh_seams_and_lr,
    weld_mesh_seam_positions, RebindOptions, RebindResult,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::vertex_to_skeletal::procrustes::{
        mat3_mul_vec, mat3_to_quat, quat_conj, quat_dot, quat_mul, quat_to_mat3, MAT3_IDENTITY,
        QUAT_IDENTITY,
    };
    use crate::ir::{
        IrAnimSequence, IrBone, IrBoneTrack, IrInfluence, IrSkeletalMesh, IrSkeleton, IrVertex,
    };
    use crate::mixer::rig::CanonicalBone;
    use convention::{
        decompose_swing_twist, quat_angle_deg, quat_from_axis_angle, vec3_dist, vec3_dot, vec3_len,
        vec3_normalize,
    };

    fn make_bone(
        name: &str,
        parent: i32,
        t: [f32; 3],
        q_local: [f32; 4],
        conv: SkeletonConvention,
        idx: usize,
    ) -> IrBone {
        let mut b = IrBone::new(name, parent);
        b.bind_translation = t;
        b.bind_rotation = local_to_stored_quat(q_local, idx, conv);
        b
    }

    fn build_biped_skeleton(
        scale_h: f32,
        arm_drop_deg: f32,
        conv: SkeletonConvention,
    ) -> IrSkeleton {
        // UT2004-style Biped rig in Z-up, facing +X, Left = +Y, Right = -Y.
        let mut skel = IrSkeleton::new();
        let add = |skel: &mut IrSkeleton, name: &str, parent: i32, t: [f32; 3], q: [f32; 4]| {
            let idx = skel.bones.len();
            skel.add_bone(make_bone(name, parent, t, q, conv, idx))
        };
        let q_id = QUAT_IDENTITY;
        let root = add(&mut skel, "Bip01", -1, [0.0, 0.0, 0.50 * scale_h], q_id);
        let pelvis = add(
            &mut skel,
            "Bip01 Pelvis",
            root as i32,
            [0.0, 0.0, 0.0],
            q_id,
        );
        let spine = add(
            &mut skel,
            "Bip01 Spine",
            pelvis as i32,
            [0.0, 0.0, 0.10 * scale_h],
            q_id,
        );
        let spine1 = add(
            &mut skel,
            "Bip01 Spine1",
            spine as i32,
            [0.0, 0.0, 0.12 * scale_h],
            q_id,
        );
        let neck = add(
            &mut skel,
            "Bip01 Neck",
            spine1 as i32,
            [0.0, 0.0, 0.12 * scale_h],
            q_id,
        );
        let _head = add(
            &mut skel,
            "Bip01 Head",
            neck as i32,
            [0.0, 0.0, 0.08 * scale_h],
            q_id,
        );

        let drop_rad = arm_drop_deg.to_radians();
        for (side, sign) in [("L", 1.0f32), ("R", -1.0f32)] {
            let clav = add(
                &mut skel,
                &format!("Bip01 {side} Clavicle"),
                spine1 as i32,
                [0.0, sign * 0.04 * scale_h, 0.08 * scale_h],
                q_id,
            );
            // Local rotation rotating +Y (left) / -Y (right) downward around X.
            let q_arm = quat_from_axis_angle([1.0, 0.0, 0.0], sign * drop_rad);
            let ua = add(
                &mut skel,
                &format!("Bip01 {side} UpperArm"),
                clav as i32,
                [0.0, sign * 0.08 * scale_h, 0.0],
                q_arm,
            );
            let fa = add(
                &mut skel,
                &format!("Bip01 {side} Forearm"),
                ua as i32,
                [0.0, sign * 0.16 * scale_h, 0.0],
                q_id,
            );
            let _hand = add(
                &mut skel,
                &format!("Bip01 {side} Hand"),
                fa as i32,
                [0.0, sign * 0.15 * scale_h, 0.0],
                q_id,
            );
            let thigh = add(
                &mut skel,
                &format!("Bip01 {side} Thigh"),
                pelvis as i32,
                [0.0, sign * 0.09 * scale_h, -0.04 * scale_h],
                q_id,
            );
            let calf = add(
                &mut skel,
                &format!("Bip01 {side} Calf"),
                thigh as i32,
                [0.0, 0.0, -0.21 * scale_h],
                q_id,
            );
            let foot = add(
                &mut skel,
                &format!("Bip01 {side} Foot"),
                calf as i32,
                [0.0, 0.0, -0.21 * scale_h],
                q_id,
            );
            let _toe = add(
                &mut skel,
                &format!("Bip01 {side} Toe0"),
                foot as i32,
                [0.08 * scale_h, 0.0, -0.03 * scale_h],
                q_id,
            );
        }
        skel
    }

    fn build_ue5_rich_skeleton(scale_h: f32, arm_drop_deg: f32, yaw_deg: f32) -> IrSkeleton {
        // UE5-style 100+ bone skeleton in Standard convention.
        let mut skel = IrSkeleton::new();
        let add = |skel: &mut IrSkeleton, name: &str, parent: i32, t: [f32; 3], q: [f32; 4]| {
            let mut b = IrBone::new(name, parent);
            b.bind_translation = t;
            b.bind_rotation = q;
            skel.add_bone(b)
        };
        let q_yaw = quat_from_axis_angle([0.0, 0.0, 1.0], yaw_deg.to_radians());
        let q_id = QUAT_IDENTITY;
        let root = add(&mut skel, "root", -1, [0.0, 0.0, 0.0], q_yaw);
        let pelvis = add(
            &mut skel,
            "pelvis",
            root as i32,
            [0.0, 0.0, 0.50 * scale_h],
            q_id,
        );
        let s1 = add(
            &mut skel,
            "spine_01",
            pelvis as i32,
            [0.0, 0.0, 0.07 * scale_h],
            q_id,
        );
        let s2 = add(
            &mut skel,
            "spine_02",
            s1 as i32,
            [0.0, 0.0, 0.06 * scale_h],
            q_id,
        );
        let s3 = add(
            &mut skel,
            "spine_03",
            s2 as i32,
            [0.0, 0.0, 0.06 * scale_h],
            q_id,
        );
        let s4 = add(
            &mut skel,
            "spine_04",
            s3 as i32,
            [0.0, 0.0, 0.06 * scale_h],
            q_id,
        );
        let s5 = add(
            &mut skel,
            "spine_05",
            s4 as i32,
            [0.0, 0.0, 0.06 * scale_h],
            q_id,
        );
        let neck1 = add(
            &mut skel,
            "neck_01",
            s5 as i32,
            [0.0, 0.0, 0.05 * scale_h],
            q_id,
        );
        let neck2 = add(
            &mut skel,
            "neck_02",
            neck1 as i32,
            [0.0, 0.0, 0.04 * scale_h],
            q_id,
        );
        let head = add(
            &mut skel,
            "head",
            neck2 as i32,
            [0.0, 0.0, 0.05 * scale_h],
            q_id,
        );

        let drop_rad = arm_drop_deg.to_radians();
        for (sfx, sign) in [("l", 1.0f32), ("r", -1.0f32)] {
            let clav = add(
                &mut skel,
                &format!("clavicle_{sfx}"),
                s5 as i32,
                [0.0, sign * 0.04 * scale_h, 0.03 * scale_h],
                q_id,
            );
            let q_arm = quat_from_axis_angle([1.0, 0.0, 0.0], sign * drop_rad);
            let ua = add(
                &mut skel,
                &format!("upperarm_{sfx}"),
                clav as i32,
                [0.0, sign * 0.08 * scale_h, 0.0],
                q_arm,
            );
            add(
                &mut skel,
                &format!("upperarm_twist_01_{sfx}"),
                ua as i32,
                [0.0, sign * 0.04 * scale_h, 0.0],
                q_id,
            );
            add(
                &mut skel,
                &format!("upperarm_twist_02_{sfx}"),
                ua as i32,
                [0.0, sign * 0.08 * scale_h, 0.0],
                q_id,
            );
            add(
                &mut skel,
                &format!("upperarm_correctiveRoot_{sfx}"),
                ua as i32,
                [0.0; 3],
                q_id,
            );
            add(
                &mut skel,
                &format!("upperarm_bicep_{sfx}"),
                ua as i32,
                [0.0; 3],
                q_id,
            );
            let la = add(
                &mut skel,
                &format!("lowerarm_{sfx}"),
                ua as i32,
                [0.0, sign * 0.16 * scale_h, 0.0],
                q_id,
            );
            add(
                &mut skel,
                &format!("lowerarm_twist_01_{sfx}"),
                la as i32,
                [0.0, sign * 0.05 * scale_h, 0.0],
                q_id,
            );
            add(
                &mut skel,
                &format!("lowerarm_twist_02_{sfx}"),
                la as i32,
                [0.0, sign * 0.10 * scale_h, 0.0],
                q_id,
            );
            add(
                &mut skel,
                &format!("lowerarm_corrective_{sfx}"),
                la as i32,
                [0.0; 3],
                q_id,
            );
            let hand = add(
                &mut skel,
                &format!("hand_{sfx}"),
                la as i32,
                [0.0, sign * 0.15 * scale_h, 0.0],
                q_id,
            );
            add(
                &mut skel,
                &format!("wrist_inner_{sfx}"),
                hand as i32,
                [0.0; 3],
                q_id,
            );
            for finger in ["thumb", "index", "middle", "ring", "pinky"] {
                let meta = add(
                    &mut skel,
                    &format!("{finger}_metacarpal_{sfx}"),
                    hand as i32,
                    [0.0, sign * 0.01 * scale_h, 0.0],
                    q_id,
                );
                let f1 = add(
                    &mut skel,
                    &format!("{finger}_01_{sfx}"),
                    meta as i32,
                    [0.0, sign * 0.01 * scale_h, 0.0],
                    q_id,
                );
                let f2 = add(
                    &mut skel,
                    &format!("{finger}_02_{sfx}"),
                    f1 as i32,
                    [0.0, sign * 0.01 * scale_h, 0.0],
                    q_id,
                );
                add(
                    &mut skel,
                    &format!("{finger}_03_{sfx}"),
                    f2 as i32,
                    [0.0, sign * 0.01 * scale_h, 0.0],
                    q_id,
                );
            }

            let thigh = add(
                &mut skel,
                &format!("thigh_{sfx}"),
                pelvis as i32,
                [0.0, sign * 0.09 * scale_h, -0.04 * scale_h],
                q_id,
            );
            add(
                &mut skel,
                &format!("thigh_twist_01_{sfx}"),
                thigh as i32,
                [0.0, 0.0, -0.05 * scale_h],
                q_id,
            );
            add(
                &mut skel,
                &format!("thigh_twist_02_{sfx}"),
                thigh as i32,
                [0.0, 0.0, -0.10 * scale_h],
                q_id,
            );
            add(
                &mut skel,
                &format!("thigh_corrective_{sfx}"),
                pelvis as i32,
                [0.0; 3],
                q_id,
            );
            let calf = add(
                &mut skel,
                &format!("calf_{sfx}"),
                thigh as i32,
                [0.0, 0.0, -0.21 * scale_h],
                q_id,
            );
            add(
                &mut skel,
                &format!("calf_twist_01_{sfx}"),
                calf as i32,
                [0.0, 0.0, -0.07 * scale_h],
                q_id,
            );
            add(
                &mut skel,
                &format!("calf_twist_02_{sfx}"),
                calf as i32,
                [0.0, 0.0, -0.14 * scale_h],
                q_id,
            );
            let foot = add(
                &mut skel,
                &format!("foot_{sfx}"),
                calf as i32,
                [0.0, 0.0, -0.21 * scale_h],
                q_id,
            );
            add(
                &mut skel,
                &format!("ankle_bck_{sfx}"),
                foot as i32,
                [0.0; 3],
                q_id,
            );
            add(
                &mut skel,
                &format!("ball_{sfx}"),
                foot as i32,
                [0.08 * scale_h, 0.0, -0.03 * scale_h],
                q_id,
            );
        }

        // UE5 IK chains hanging off root (NOT off hand/foot!) + cloth + facial + extras to reach >100 bones.
        let ik_foot_root = add(&mut skel, "ik_foot_root", root as i32, [0.0; 3], q_id);
        add(&mut skel, "ik_foot_l", ik_foot_root as i32, [0.0; 3], q_id);
        add(&mut skel, "ik_foot_r", ik_foot_root as i32, [0.0; 3], q_id);
        let ik_hand_root = add(&mut skel, "ik_hand_root", root as i32, [0.0; 3], q_id);
        let ik_hand_gun = add(
            &mut skel,
            "ik_hand_gun",
            ik_hand_root as i32,
            [0.0; 3],
            q_id,
        );
        add(&mut skel, "ik_hand_l", ik_hand_gun as i32, [0.0; 3], q_id);
        add(&mut skel, "ik_hand_r", ik_hand_gun as i32, [0.0; 3], q_id);

        for i in 1..=8 {
            add(
                &mut skel,
                &format!("hair_{i:02}"),
                head as i32,
                [0.0; 3],
                q_id,
            );
        }
        for i in 1..=8 {
            add(
                &mut skel,
                &format!("cape_{i:02}"),
                s4 as i32,
                [0.0; 3],
                q_id,
            );
        }
        for side in ["l", "r"] {
            for i in 1..=5 {
                add(
                    &mut skel,
                    &format!("skirt_{side}_{i:02}"),
                    pelvis as i32,
                    [0.0; 3],
                    q_id,
                );
            }
        }
        for extra in [
            "corrective_sternum",
            "clavicle_pec_l",
            "clavicle_pec_r",
            "nf_b_jaw",
            "weapon_r",
            "weapon_l",
        ] {
            add(&mut skel, extra, s5 as i32, [0.0; 3], q_id);
        }

        assert!(skel.bones.len() >= 100, "bone count={}", skel.bones.len());
        skel
    }

    #[test]
    fn convention_detect_and_lossless_roundtrip() {
        // Multi-bone rotated chain + extra root (b > 0 with parent == -1) to test strict b > 0 rule.
        let mut skel = IrSkeleton::new();
        let q_root = quat_from_axis_angle([0.0, 0.0, 1.0], 0.6);
        let q_child1 = quat_from_axis_angle([0.0, 1.0, 0.0], 0.9);
        let q_child2 = quat_from_axis_angle([1.0, 0.0, 0.0], 0.7);
        let q_root2 = quat_from_axis_angle([0.0, 0.0, 1.0], 0.5);

        skel.add_bone(make_bone(
            "root",
            -1,
            [0.0, 0.0, 5.0],
            q_root,
            SkeletonConvention::Standard,
            0,
        ));
        skel.add_bone(make_bone(
            "mid",
            0,
            [10.0, 0.0, 0.0],
            q_child1,
            SkeletonConvention::Standard,
            1,
        ));
        skel.add_bone(make_bone(
            "tip",
            1,
            [12.0, 0.0, 0.0],
            q_child2,
            SkeletonConvention::Standard,
            2,
        ));
        skel.add_bone(make_bone(
            "root2",
            -1,
            [1.0, 2.0, 3.0],
            q_root2,
            SkeletonConvention::Standard,
            3,
        ));

        let g_std = eval_world_bind_transforms(&skel, SkeletonConvention::Standard);
        let mut mesh_std = IrSkeletalMesh::new("std_mesh");
        mesh_std.skeleton = skel.clone();
        for (b, &(_, pos)) in g_std.iter().enumerate() {
            let mut v = IrVertex::new(pos, [0.0, 0.0]);
            v.influences.push(IrInfluence {
                bone: b as u32,
                weight: 1.0,
            });
            mesh_std.add_vertex(v);
        }
        assert_eq!(
            detect_convention(&mesh_std, &skel),
            SkeletonConvention::Standard
        );

        let anim_std = IrAnimSequence {
            name: "Move".into(),
            rate: 30.0,
            num_frames: 3,
            tracks: vec![
                IrBoneTrack {
                    bone: 0,
                    times: vec![0.0, 1.0 / 30.0, 2.0 / 30.0],
                    rotations: vec![
                        q_root,
                        quat_from_axis_angle([0.0, 0.0, 1.0], 1.1),
                        quat_from_axis_angle([0.0, 0.0, 1.0], 1.4),
                    ],
                    translations: vec![[0.0, 0.0, 5.0]; 3],
                    scales: Vec::new(),
                },
                IrBoneTrack {
                    bone: 1,
                    times: vec![0.0, 1.0 / 30.0, 2.0 / 30.0],
                    rotations: vec![
                        q_child1,
                        quat_from_axis_angle([0.0, 1.0, 0.0], 1.2),
                        quat_from_axis_angle([0.0, 1.0, 0.0], 0.3),
                    ],
                    translations: vec![[10.0, 0.0, 0.0]; 3],
                    scales: Vec::new(),
                },
                IrBoneTrack {
                    bone: 3,
                    times: vec![0.0, 1.0 / 30.0, 2.0 / 30.0],
                    rotations: vec![q_root2; 3],
                    translations: vec![[1.0, 2.0, 3.0]; 3],
                    scales: Vec::new(),
                },
            ],
            notifies: Vec::new(),
            curves: Vec::new(),
        };
        let frame_std: Vec<_> = (0..3)
            .map(|f| eval_world_frame_transforms(&skel, &anim_std, f, SkeletonConvention::Standard))
            .collect();

        let mut skel_leg = skel.clone();
        let mut anims_leg = vec![anim_std];
        convert_skeleton_to_legacy_unreal(
            &mut skel_leg,
            &mut anims_leg,
            SkeletonConvention::Standard,
        );

        // Verify b == 0 stayed unconjugated and b > 0 (including root2 b == 3!) was conjugated.
        assert!(quat_angle_deg(skel_leg.bones[0].bind_rotation, q_root) < 1e-4);
        assert!(quat_angle_deg(skel_leg.bones[3].bind_rotation, quat_conj(q_root2)) < 1e-4);

        let g_leg = eval_world_bind_transforms(&skel_leg, SkeletonConvention::LegacyUnreal);
        for b in 0..4 {
            assert!(
                vec3_dist(g_std[b].1, g_leg[b].1) < 1e-4,
                "bind pos mismatch bone {b}"
            );
            let qa = mat3_to_quat(&g_std[b].0);
            let qb = mat3_to_quat(&g_leg[b].0);
            assert!(quat_angle_deg(qa, qb) < 1e-3, "bind rot mismatch bone {b}");
        }

        let mut mesh_leg = IrSkeletalMesh::new("leg_mesh");
        mesh_leg.skeleton = skel_leg.clone();
        for (b, &(_, pos)) in g_leg.iter().enumerate() {
            let mut v = IrVertex::new(pos, [0.0, 0.0]);
            v.influences.push(IrInfluence {
                bone: b as u32,
                weight: 1.0,
            });
            mesh_leg.add_vertex(v);
        }
        assert_eq!(
            detect_convention(&mesh_leg, &skel_leg),
            SkeletonConvention::LegacyUnreal
        );

        for (f, want_f) in frame_std.iter().enumerate() {
            let got_f = eval_world_frame_transforms(
                &skel_leg,
                &anims_leg[0],
                f,
                SkeletonConvention::LegacyUnreal,
            );
            for b in 0..4 {
                assert!(
                    vec3_dist(want_f[b].1, got_f[b].1) < 1e-4,
                    "frame {f} bone {b} pos"
                );
                assert!(
                    quat_angle_deg(mat3_to_quat(&want_f[b].0), mat3_to_quat(&got_f[b].0)) < 1e-3,
                    "frame {f} bone {b} rot"
                );
            }
        }
    }

    #[test]
    fn convention_cycle_and_oob_parent_guards() {
        let mut skel = IrSkeleton::new();
        let mut b0 = IrBone::new("a", 1); // cycle 0 <-> 1
        b0.bind_translation = [1.0, 0.0, 0.0];
        let mut b1 = IrBone::new("b", 0);
        b1.bind_translation = [0.0, 2.0, 0.0];
        let mut b2 = IrBone::new("c", 99); // OOB parent
        b2.bind_translation = [0.0, 0.0, 3.0];
        let mut b3 = IrBone::new("d", 3); // self-parent
        b3.bind_translation = [4.0, 0.0, 0.0];
        skel.add_bone(b0);
        skel.add_bone(b1);
        skel.add_bone(b2);
        skel.add_bone(b3);

        let g = eval_world_bind_transforms(&skel, SkeletonConvention::LegacyUnreal);
        assert_eq!(g.len(), 4);
        assert!(g.iter().all(|(_, t)| t.iter().all(|x| x.is_finite())));
    }

    #[test]
    fn collapse_ue5_100_bones_and_cross_engine_names_with_lr_guard() {
        let mut ue5 = build_ue5_rich_skeleton(180.0, 45.0, 0.0);
        // Adversarial Left-named bone parented under a Right bone!
        let r_hand = ue5.bone_index("hand_r").unwrap();
        let mut adv_l = IrBone::new("cape_left_stray_l", r_hand as i32);
        adv_l.bind_translation = [1.0, 0.0, 0.0];
        let adv_idx = ue5.add_bone(adv_l);

        let biped = build_biped_skeleton(91.5, 0.0, SkeletonConvention::LegacyUnreal);
        let map = build_collapse_map(&ue5, &biped);

        assert!(
            map.folded_bone_count() >= 75,
            "folded={}",
            map.folded_bone_count()
        );
        assert_eq!(
            map.src_to_dst[ue5.bone_index("upperarm_twist_01_l").unwrap()],
            biped.bone_index("Bip01 L UpperArm").unwrap()
        );
        assert_eq!(
            map.src_to_dst[ue5.bone_index("lowerarm_twist_02_r").unwrap()],
            biped.bone_index("Bip01 R Forearm").unwrap()
        );
        assert_eq!(
            map.src_to_dst[ue5.bone_index("ik_hand_l").unwrap()],
            biped.bone_index("Bip01 L Hand").unwrap()
        );
        assert_eq!(
            map.src_to_dst[ue5.bone_index("ik_foot_r").unwrap()],
            biped.bone_index("Bip01 R Foot").unwrap()
        );
        assert_eq!(
            map.src_to_dst[ue5.bone_index("index_metacarpal_l").unwrap()],
            biped.bone_index("Bip01 L Hand").unwrap()
        );
        assert_eq!(
            map.src_to_dst[ue5.bone_index("thigh_corrective_l").unwrap()],
            biped.bone_index("Bip01 L Thigh").unwrap()
        );
        // Adversarial Left bone under Right hand must NEVER collapse onto Right side.
        assert_ne!(map.dst_side[map.src_to_dst[adv_idx]], BodySide::Right);

        // Verify UE2/UC2/K_Nali/UE3 classifications & twist metadata.
        let mut multi = IrSkeleton::new();
        let p = multi.add_bone(IrBone::new("b_hips", -1));
        let la = multi.add_bone(IrBone::new("b_LeftForeArm", p as i32));
        let roll = multi.add_bone(IrBone::new("b_LeftArmRoll", la as i32));
        let nali_a = multi.add_bone(IrBone::new("b_armAL_hand", p as i32));
        let nali_b = multi.add_bone(IrBone::new("b_armBL_hand", p as i32));
        let krall_c = multi.add_bone(IrBone::new("b_LeftLegCannon", p as i32));
        let uc2_u = multi.add_bone(IrBone::new("nf_b_armupper_R", p as i32));

        let m2 = build_collapse_map(&multi, &biped);
        assert_eq!(m2.src_twist[roll], Some(TwistRole::ForearmRoll));
        assert_eq!(m2.src_canonical[nali_a], Some(CanonicalBone::LeftHand));
        assert_eq!(m2.src_canonical[nali_b], None);
        assert_eq!(m2.src_side[krall_c], BodySide::Left);
        assert_eq!(m2.src_canonical[uc2_u], Some(CanonicalBone::RightUpperArm));
        assert_eq!(
            m2.src_to_dst[uc2_u],
            biped.bone_index("Bip01 R UpperArm").unwrap()
        );
    }

    fn weighted_triangle(bone: u32) -> IrSkeletalMesh {
        let mut mesh = IrSkeletalMesh::new("triangle");
        for p in [[0.0, 0.0, 50.0], [0.0, 1.0, 50.0], [0.0, 0.0, 51.0]] {
            let mut v = IrVertex::new(p, [0.0; 2]);
            v.influences.push(IrInfluence { bone, weight: 1.0 });
            mesh.add_vertex(v);
        }
        mesh.indices = vec![0, 1, 2];
        mesh
    }

    #[test]
    fn rebind_repairs_placeholder_normals_before_rotation() {
        let conv = SkeletonConvention::Standard;
        let src = build_biped_skeleton(100.0, 0.0, conv);
        let mut mesh = weighted_triangle(src.bone_index("Bip01 Pelvis").unwrap() as u32);
        mesh.skeleton = src;
        let mut dst = mesh.skeleton.clone();
        dst.bones[0].bind_rotation = quat_from_axis_angle([1.0, 0.0, 0.0], 90f32.to_radians());
        let rebind = |src: &IrSkeletalMesh| {
            rebind_mesh_to_skeleton(src, &dst, conv, &RebindOptions::default())
                .unwrap()
                .mesh
        };

        let out = rebind(&mesh);
        let face = crate::ir::mesh::smooth_vertex_normals(&out)[0];
        for v in &out.vertices {
            assert!(vec3_dot(v.normal, face) > 0.9999, "{:?}", v.normal);
        }

        // Authored normals should rotate with the mesh, even if they differ from the face.
        for v in &mut mesh.vertices {
            v.normal = [-0.8, 0.6, 0.0];
        }
        for v in rebind(&mesh).vertices {
            assert!(
                vec3_dist(v.normal, [-0.8, 0.0, 0.6]) < 1e-4,
                "{:?}",
                v.normal
            );
        }
    }

    #[test]
    fn rebind_mode_b1_a_pose_ue5_to_t_pose_biped_with_seam_sync_and_4bone_fold() {
        // Source: 180cm UE5 skeleton in A-pose (45 deg drop) facing +Y (90 deg yaw), Standard convention.
        let src_skel = build_ue5_rich_skeleton(180.0, 45.0, 90.0);
        let src_bind = eval_world_bind_transforms(&src_skel, SkeletonConvention::Standard);

        let mut src_mesh = IrSkeletalMesh::new("ue5_char");
        src_mesh.skeleton = src_skel.clone();

        let pelvis = src_skel.bone_index("pelvis").unwrap() as u32;
        let s1 = src_skel.bone_index("spine_01").unwrap() as u32;
        let s3 = src_skel.bone_index("spine_03").unwrap() as u32;
        let s5 = src_skel.bone_index("spine_05").unwrap() as u32;
        let head = src_skel.bone_index("head").unwrap() as u32;
        let ua_l = src_skel.bone_index("upperarm_l").unwrap() as u32;
        let ua_t_l = src_skel.bone_index("upperarm_twist_01_l").unwrap() as u32;
        let la_l = src_skel.bone_index("lowerarm_l").unwrap() as u32;
        let la_t_l = src_skel.bone_index("lowerarm_twist_01_l").unwrap() as u32;
        let hand_l = src_skel.bone_index("hand_l").unwrap() as u32;
        let idx_l = src_skel.bone_index("index_01_l").unwrap() as u32;
        let calf_l = src_skel.bone_index("calf_l").unwrap() as u32;
        let foot_l = src_skel.bone_index("foot_l").unwrap() as u32;
        let ua_r = src_skel.bone_index("upperarm_r").unwrap() as u32;
        let hand_r = src_skel.bone_index("hand_r").unwrap() as u32;

        // Helper to push a vertex with >4 influences (testing 8->4 folding).
        let add_v =
            |m: &mut IrSkeletalMesh, p: [f32; 3], uv: [f32; 2], infs: &[(u32, f32)]| -> u32 {
                let mut v = IrVertex::new(p, uv);
                v.influences = infs
                    .iter()
                    .map(|&(bone, weight)| IrInfluence { bone, weight })
                    .collect();
                m.add_vertex(v)
            };

        // Torso triangle + UV seam pair on pelvis/spine (6 influences).
        let torso_infs = [
            (pelvis, 0.25),
            (s1, 0.25),
            (s3, 0.20),
            (s5, 0.15),
            (head, 0.10),
            (calf_l, 0.05),
        ];
        let t0 = add_v(
            &mut src_mesh,
            src_bind[pelvis as usize].1,
            [0.1, 0.1],
            &torso_infs,
        );
        let t1 = add_v(
            &mut src_mesh,
            [
                src_bind[s5 as usize].1[0] + 6.0,
                src_bind[s5 as usize].1[1],
                src_bind[s5 as usize].1[2],
            ],
            [0.4, 0.4],
            &torso_infs,
        );
        // Seam wedge at exact same bind position as t1 with slightly perturbed UV & 6 infs.
        let t1_seam = add_v(
            &mut src_mesh,
            [
                src_bind[s5 as usize].1[0] + 6.0,
                src_bind[s5 as usize].1[1],
                src_bind[s5 as usize].1[2],
            ],
            [0.9, 0.4],
            &torso_infs,
        );
        let t2 = add_v(
            &mut src_mesh,
            src_bind[head as usize].1,
            [0.2, 0.9],
            &[(head, 1.0)],
        );
        src_mesh
            .indices
            .extend_from_slice(&[t0, t1, t2, t0, t2, t1_seam]);

        // Left forearm cylinder slice with thickness 6 cm perpendicular to arm (Z offset),
        // carrying 6 influences including twist, finger, and a tiny 0.03 cross-limb leak to hand_r!
        let la_p = src_bind[la_l as usize].1;
        let hand_p = src_bind[hand_l as usize].1;
        let mid_arm = [
            0.5 * (la_p[0] + hand_p[0]),
            0.5 * (la_p[1] + hand_p[1]),
            0.5 * (la_p[2] + hand_p[2]),
        ];
        let arm_infs = [
            (la_l, 0.35),
            (la_t_l, 0.25),
            (hand_l, 0.17),
            (idx_l, 0.10),
            (ua_l, 0.05),
            (ua_t_l, 0.05),
            (hand_r, 0.03), // should be stripped by L/R guard!
        ];
        let a0 = add_v(
            &mut src_mesh,
            [mid_arm[0], mid_arm[1], mid_arm[2] + 6.0],
            [0.2, 0.2],
            &arm_infs,
        );
        let a1 = add_v(
            &mut src_mesh,
            [mid_arm[0] + 6.0, mid_arm[1], mid_arm[2]],
            [0.3, 0.2],
            &arm_infs,
        );
        let a2 = add_v(
            &mut src_mesh,
            [mid_arm[0], mid_arm[1], mid_arm[2] - 6.0],
            [0.2, 0.3],
            &arm_infs,
        );
        // UV seam duplicate of a0!
        let a0_seam = add_v(
            &mut src_mesh,
            [mid_arm[0], mid_arm[1], mid_arm[2] + 6.0],
            [0.8, 0.2],
            &arm_infs,
        );
        src_mesh
            .indices
            .extend_from_slice(&[a0, a1, a2, a0_seam, a2, a1]);

        // Foot sole anchor & right arm anchor so bounds & landmarks are grounded cleanly.
        let foot_p = src_bind[foot_l as usize].1;
        add_v(
            &mut src_mesh,
            [foot_p[0], foot_p[1], 0.0],
            [0.0, 0.0],
            &[(foot_l, 1.0)],
        );
        add_v(
            &mut src_mesh,
            src_bind[ua_r as usize].1,
            [0.5, 0.5],
            &[(ua_r, 1.0)],
        );

        let dst_skel = build_biped_skeleton(90.0, 0.0, SkeletonConvention::LegacyUnreal);
        let dst_bind = eval_world_bind_transforms(&dst_skel, SkeletonConvention::LegacyUnreal);

        let res = rebind_mesh_to_skeleton(
            &src_mesh,
            &dst_skel,
            SkeletonConvention::LegacyUnreal,
            &RebindOptions::default(),
        )
        .unwrap();

        assert!(
            (res.scale_applied - 0.5).abs() < 0.05,
            "scale={}",
            res.scale_applied
        );
        assert!(res.seam_groups >= 2, "seam_groups={}", res.seam_groups);
        assert!(res.folded_bones >= 75, "folded={}", res.folded_bones);
        // Yaw was 90 deg -> aligning back to +X applies ~ -90 deg (-PI/2).
        assert!(
            (res.yaw_applied_rad.abs() - std::f32::consts::FRAC_PI_2).abs() < 0.1,
            "yaw={}",
            res.yaw_applied_rad
        );

        for (vi, v) in res.mesh.vertices.iter().enumerate() {
            assert!(
                !v.influences.is_empty() && v.influences.len() <= 4,
                "v{vi} len={}",
                v.influences.len()
            );
            let sum: f32 = v.influences.iter().map(|i| i.weight).sum();
            assert!((sum - 1.0).abs() < 1e-4, "v{vi} weight sum={sum}");
        }

        // Seam wedges must have exact identical positions and weights.
        assert_eq!(
            res.mesh.vertices[t1 as usize].position,
            res.mesh.vertices[t1_seam as usize].position
        );
        assert_eq!(
            res.mesh.vertices[t1 as usize].influences,
            res.mesh.vertices[t1_seam as usize].influences
        );
        assert_eq!(
            res.mesh.vertices[a0 as usize].position,
            res.mesh.vertices[a0_seam as usize].position
        );
        assert_eq!(
            res.mesh.vertices[a0 as usize].influences,
            res.mesh.vertices[a0_seam as usize].influences
        );

        // Left arm cylinder vertex must land near target T-pose forearm midpoint AND preserve ~3 UU radius (6cm * 0.5)!
        let dst_fa = dst_bind[dst_skel.bone_index("Bip01 L Forearm").unwrap()].1;
        let dst_hand = dst_bind[dst_skel.bone_index("Bip01 L Hand").unwrap()].1;
        let dst_mid = [
            0.5 * (dst_fa[0] + dst_hand[0]),
            0.5 * (dst_fa[1] + dst_hand[1]),
            0.5 * (dst_fa[2] + dst_hand[2]),
        ];
        let radius_after = vec3_dist(res.mesh.vertices[a0 as usize].position, dst_mid);
        assert!(
            (radius_after - 3.0).abs() < 0.35,
            "arm thickness distorted: radius_after={radius_after}, pos={:?}, dst_mid={dst_mid:?}",
            res.mesh.vertices[a0 as usize].position
        );
        // L/R guard must have removed hand_r completely.
        let dst_r_hand = dst_skel.bone_index("Bip01 R Hand").unwrap() as u32;
        assert!(
            res.mesh.vertices[a0 as usize]
                .influences
                .iter()
                .all(|i| i.bone != dst_r_hand),
            "right-hand leak survived L/R guard"
        );

        let report =
            evaluate_precision_port(&res.mesh, SkeletonConvention::LegacyUnreal, &[], None);
        assert!(report.passed, "rebind gate failed: {:?}", report.notes);
        assert_eq!(report.seam_tear_max_uu, 0.0);
        assert_eq!(report.cross_limb_violations, 0);
    }

    #[test]
    fn motion_fit_mode_b2_preserves_lengths_distributes_roll_and_solves_weapon_grip() {
        // Source: A-pose (30 deg drop) Biped in Standard convention; target: T-pose UT3-style rig
        // with `b_LeftArmRoll` in LegacyUnreal convention!
        let src_skel = build_biped_skeleton(100.0, 30.0, SkeletonConvention::Standard);
        let mut dst_skel = IrSkeleton::new();
        let add_dst = |s: &mut IrSkeleton, name: &str, p: i32, t: [f32; 3]| -> usize {
            let idx = s.bones.len();
            s.add_bone(make_bone(
                name,
                p,
                t,
                QUAT_IDENTITY,
                SkeletonConvention::LegacyUnreal,
                idx,
            ))
        };
        let d_root = add_dst(&mut dst_skel, "b_Root", -1, [0.0, 0.0, 45.0]);
        let d_pelv = add_dst(&mut dst_skel, "b_Hips", d_root as i32, [0.0, 0.0, 0.0]);
        let d_spine = add_dst(&mut dst_skel, "b_Spine", d_pelv as i32, [0.0, 0.0, 12.0]);
        let d_chest = add_dst(&mut dst_skel, "b_Spine2", d_spine as i32, [0.0, 0.0, 12.0]);
        let d_neck = add_dst(&mut dst_skel, "b_Neck", d_chest as i32, [0.0, 0.0, 10.0]);
        let _d_head = add_dst(&mut dst_skel, "b_Head", d_neck as i32, [0.0, 0.0, 8.0]);
        let d_clav = add_dst(&mut dst_skel, "b_LeftClav", d_chest as i32, [0.0, 4.0, 7.0]);
        let d_ua = add_dst(&mut dst_skel, "b_LeftArm", d_clav as i32, [0.0, 8.0, 0.0]);
        let d_fa = add_dst(
            &mut dst_skel,
            "b_LeftForeArm",
            d_ua as i32,
            [0.0, 16.0, 0.0],
        );
        let d_roll = add_dst(&mut dst_skel, "b_LeftArmRoll", d_fa as i32, [0.0, 8.0, 0.0]);
        let d_hand = add_dst(&mut dst_skel, "b_LeftHand", d_fa as i32, [0.0, 15.0, 0.0]);
        let d_rclav = add_dst(
            &mut dst_skel,
            "b_RightClav",
            d_chest as i32,
            [0.0, -4.0, 7.0],
        );
        let d_rua = add_dst(
            &mut dst_skel,
            "b_RightArm",
            d_rclav as i32,
            [0.0, -8.0, 0.0],
        );
        let d_rfa = add_dst(
            &mut dst_skel,
            "b_RightForeArm",
            d_rua as i32,
            [0.0, -16.0, 0.0],
        );
        let _d_rhand = add_dst(
            &mut dst_skel,
            "b_RightHand",
            d_rfa as i32,
            [0.0, -15.0, 0.0],
        );
        let d_lt = add_dst(
            &mut dst_skel,
            "b_LeftLegUpper",
            d_pelv as i32,
            [0.0, 9.0, -4.0],
        );
        let d_lc = add_dst(&mut dst_skel, "b_LeftLeg", d_lt as i32, [0.0, 0.0, -20.0]);
        let _d_lf = add_dst(&mut dst_skel, "b_LeftAnkle", d_lc as i32, [0.0, 0.0, -20.0]);
        let d_rt = add_dst(
            &mut dst_skel,
            "b_RightLegUpper",
            d_pelv as i32,
            [0.0, -9.0, -4.0],
        );
        let d_rc = add_dst(&mut dst_skel, "b_RightLeg", d_rt as i32, [0.0, 0.0, -20.0]);
        let _d_rf = add_dst(
            &mut dst_skel,
            "b_RightAnkle",
            d_rc as i32,
            [0.0, 0.0, -20.0],
        );

        // Animate source: 4 frames where Left UpperArm raises 30 deg to T-pose & Left Hand twists 80 deg around forearm (+Y)!
        let src_l_ua = src_skel.bone_index("Bip01 L UpperArm").unwrap();
        let src_l_hand = src_skel.bone_index("Bip01 L Hand").unwrap();
        let q_raise = quat_mul(
            quat_from_axis_angle([1.0, 0.0, 0.0], -30.0f32.to_radians()),
            src_skel.bones[src_l_ua].bind_rotation,
        );
        let q_twist80 = quat_from_axis_angle([0.0, 1.0, 0.0], 80.0f32.to_radians());
        let q_twist40 = quat_from_axis_angle([0.0, 1.0, 0.0], 40.0f32.to_radians());
        let src_anim = IrAnimSequence {
            name: "RunF".into(),
            rate: 30.0,
            num_frames: 4,
            tracks: vec![
                IrBoneTrack {
                    bone: src_l_ua,
                    times: vec![0.0, 1.0 / 30.0, 2.0 / 30.0, 3.0 / 30.0],
                    rotations: vec![
                        src_skel.bones[src_l_ua].bind_rotation,
                        q_raise,
                        q_raise,
                        src_skel.bones[src_l_ua].bind_rotation,
                    ],
                    translations: vec![src_skel.bones[src_l_ua].bind_translation; 4],
                    scales: Vec::new(),
                },
                IrBoneTrack {
                    bone: src_l_hand,
                    times: vec![0.0, 1.0 / 30.0, 2.0 / 30.0, 3.0 / 30.0],
                    rotations: vec![
                        QUAT_IDENTITY,
                        q_twist40,
                        q_twist80,
                        quat_from_axis_angle([0.0, 1.0, 0.0], 10.0f32.to_radians()),
                    ],
                    translations: vec![src_skel.bones[src_l_hand].bind_translation; 4],
                    scales: Vec::new(),
                },
            ],
            notifies: Vec::new(),
            curves: Vec::new(),
        };

        let opts_open = MotionFitOptions {
            distribute_twist_ratio: 0.5,
            enforce_loop_closure: false,
            target_convention: SkeletonConvention::LegacyUnreal,
        };
        let retargeted = retarget_animation_precision(
            &src_skel,
            SkeletonConvention::Standard,
            &src_anim,
            &dst_skel,
            SkeletonConvention::LegacyUnreal,
            &opts_open,
        );

        let dst_bind = eval_world_bind_transforms(&dst_skel, SkeletonConvention::LegacyUnreal);
        // Verify constant target bone lengths on all non-root bones across all frames,
        // and verify roll bone received ~50% (40 deg) twist on frame 2 while hand kept ~80 deg!
        for f in 0..4 {
            let pg = eval_world_frame_transforms(
                &dst_skel,
                &retargeted,
                f,
                SkeletonConvention::LegacyUnreal,
            );
            for (b, bone) in dst_skel.bones.iter().enumerate().skip(1) {
                let p = bone.parent as usize;
                let bind_len = vec3_dist(dst_bind[b].1, dst_bind[p].1);
                let frame_len = vec3_dist(pg[b].1, pg[p].1);
                assert!(
                    (bind_len - frame_len).abs() < 1e-3,
                    "bone {b} length drifted on frame {f}: {bind_len} vs {frame_len}"
                );
            }
            if f == 2 {
                // On frame 2, source arm is at T-pose (+Y) with 80 deg hand twist; roll bone should get 40 deg.
                let roll_q = stored_to_local_quat(
                    retargeted.tracks[d_roll].rotations[f],
                    d_roll,
                    SkeletonConvention::LegacyUnreal,
                );
                let (_, _, roll_ang) = decompose_swing_twist(roll_q, [0.0, 1.0, 0.0]);
                assert!(
                    (roll_ang.to_degrees() - 40.0).abs() < 0.5,
                    "roll bone twist = {:.2} deg (expected 40)",
                    roll_ang.to_degrees()
                );

                let hand_q = mat3_to_quat(&pg[d_hand].0);
                let (_, _, hand_ang) = decompose_swing_twist(hand_q, [0.0, 1.0, 0.0]);
                assert!(
                    (hand_ang.to_degrees() - 80.0).abs() < 0.5,
                    "distal hand twist drifted = {:.2} deg (expected 80)",
                    hand_ang.to_degrees()
                );
            }
        }

        // Verify loop closure & zero quat sign flips when enforce_loop_closure is enabled.
        let opts_closed = MotionFitOptions {
            distribute_twist_ratio: 0.5,
            enforce_loop_closure: true,
            target_convention: SkeletonConvention::LegacyUnreal,
        };
        let retargeted_closed = retarget_animation_precision(
            &src_skel,
            SkeletonConvention::Standard,
            &src_anim,
            &dst_skel,
            SkeletonConvention::LegacyUnreal,
            &opts_closed,
        );
        for tr in &retargeted_closed.tracks {
            for w in tr.rotations.windows(2) {
                assert!(quat_dot(w[0], w[1]) >= 0.0);
            }
            assert!(
                quat_angle_deg(tr.rotations[0], *tr.rotations.last().unwrap()) < 1e-3,
                "loop seam not closed on bone {}",
                tr.bone
            );
        }

        // Test `solve_weapon_grip_basis` across 4 distinct rig families (Biped, nf_b_*, b_*, UE5).
        let stock_rot = quat_to_mat3(quat_from_axis_angle([0.0, 1.0, 0.0], -0.2));
        let barrel_want = vec3_normalize([0.9, 0.2, 0.15]).unwrap();
        for (name, hand_q, conv) in [
            (
                "Bip01 R Hand",
                quat_from_axis_angle([0.3, -0.7, 0.6], 1.1),
                SkeletonConvention::LegacyUnreal,
            ),
            (
                "nf_b_hand_R",
                quat_from_axis_angle([-0.5, 0.2, 0.8], 1.7),
                SkeletonConvention::LegacyUnreal,
            ),
            (
                "b_RightHand",
                quat_from_axis_angle([0.0, 0.9, -0.4], 0.8),
                SkeletonConvention::LegacyUnreal,
            ),
            (
                "hand_r",
                quat_from_axis_angle([0.6, 0.6, 0.5], 2.1),
                SkeletonConvention::Standard,
            ),
        ] {
            let mut s = IrSkeleton::new();
            s.add_bone(make_bone("pelvis", -1, [0.0; 3], QUAT_IDENTITY, conv, 0));
            let hb = s.add_bone(make_bone(name, 0, [5.0, -10.0, 40.0], hand_q, conv, 1));
            let local_xf =
                solve_weapon_grip_basis(&s, conv, None, hb, (stock_rot, [0.0; 3]), barrel_want)
                    .unwrap();
            let wb = s.add_bone(make_bone(
                "ut_righthand",
                hb as i32,
                local_xf.1,
                mat3_to_quat(&local_xf.0),
                conv,
                2,
            ));
            let g = eval_world_bind_transforms(&s, conv);
            let fwd = vec3_normalize(mat3_mul_vec(&g[wb].0, [1.0, 0.0, 0.0])).unwrap();
            let bdot = vec3_dot(fwd, barrel_want);
            assert!(bdot > 0.999, "rig {name}: barrel_dot={bdot}");
        }
    }

    #[test]
    fn gate_passes_clean_port_and_catches_each_failure_mode() {
        let mut skel = IrSkeleton::new();
        let pelv = skel.add_bone(make_bone(
            "Bip01 Pelvis",
            -1,
            [0.0, 0.0, 50.0],
            QUAT_IDENTITY,
            SkeletonConvention::LegacyUnreal,
            0,
        ));
        let l_hand = skel.add_bone(make_bone(
            "Bip01 L Hand",
            pelv as i32,
            [0.0, 20.0, 0.0],
            QUAT_IDENTITY,
            SkeletonConvention::LegacyUnreal,
            1,
        ));
        let r_hand = skel.add_bone(make_bone(
            "Bip01 R Hand",
            pelv as i32,
            [0.0, -20.0, 0.0],
            QUAT_IDENTITY,
            SkeletonConvention::LegacyUnreal,
            2,
        ));
        let barrel_want = [1.0, 0.0, 0.0];
        let mut weap = IrBone::new("Bone_weapon", r_hand as i32);
        weap.bind_translation = [1.0, 0.0, 0.0];
        skel.add_bone(weap);

        let mut mesh = IrSkeletalMesh::new("clean");
        mesh.skeleton = skel.clone();
        let push_v = |m: &mut IrSkeletalMesh, p: [f32; 3], b: u32| -> u32 {
            let mut v = IrVertex::new(p, [0.0, 0.0]);
            v.influences.push(IrInfluence {
                bone: b,
                weight: 1.0,
            });
            m.add_vertex(v)
        };
        let v0 = push_v(&mut mesh, [0.0, 18.0, 50.0], l_hand as u32);
        let v1 = push_v(&mut mesh, [2.0, 20.0, 50.0], l_hand as u32);
        let v2 = push_v(&mut mesh, [0.0, 20.0, 52.0], l_hand as u32);
        let v0_seam = push_v(&mut mesh, [0.0, 18.0, 50.0], l_hand as u32);
        mesh.indices = vec![v0, v1, v2, v0_seam, v2, v1];

        let q_small = quat_from_axis_angle([0.0, 0.0, 1.0], 0.2);
        let anim_ok = IrAnimSequence {
            name: "Idle_Rifle".into(),
            rate: 30.0,
            num_frames: 3,
            tracks: vec![IrBoneTrack {
                bone: l_hand,
                times: vec![0.0, 1.0 / 30.0, 2.0 / 30.0],
                rotations: vec![QUAT_IDENTITY, q_small, QUAT_IDENTITY],
                translations: vec![[0.0, 20.0, 0.0]; 3],
                scales: Vec::new(),
            }],
            notifies: Vec::new(),
            curves: Vec::new(),
        };

        let anim_slice = std::slice::from_ref(&anim_ok);
        let rep_ok = evaluate_precision_port(
            &mesh,
            SkeletonConvention::LegacyUnreal,
            anim_slice,
            Some(barrel_want),
        );
        assert!(rep_ok.passed, "expected pass, got {:?}", rep_ok.notes);
        assert_eq!(rep_ok.seam_group_count, 1);
        assert!(rep_ok.barrel_dot.unwrap() > 0.999);

        // 1. Cross-limb violation (> 0.05 on opposite side)
        let mut mesh_x = mesh.clone();
        mesh_x.vertices[0].influences = vec![
            IrInfluence {
                bone: l_hand as u32,
                weight: 0.90,
            },
            IrInfluence {
                bone: r_hand as u32,
                weight: 0.10,
            },
        ];
        mesh_x.vertices[3].influences = mesh_x.vertices[0].influences.clone();
        let rep_x =
            evaluate_precision_port(&mesh_x, SkeletonConvention::LegacyUnreal, anim_slice, None);
        assert!(!rep_x.passed);
        assert!(rep_x.cross_limb_violations > 0);

        // 2. Seam tear when seam wedges carry differing bone weights under animation.
        let mut mesh_tear = mesh.clone();
        mesh_tear.vertices[3].influences = vec![IrInfluence {
            bone: pelv as u32,
            weight: 1.0,
        }];
        let rep_tear = evaluate_precision_port(
            &mesh_tear,
            SkeletonConvention::LegacyUnreal,
            anim_slice,
            None,
        );
        assert!(!rep_tear.passed);
        assert!(rep_tear.seam_tear_max_uu > 0.1);

        // 3. Quat flip + bad loop seam (> 15 deg).
        let mut anim_bad = anim_ok.clone();
        anim_bad.tracks[0].rotations = vec![
            QUAT_IDENTITY,
            [-q_small[0], -q_small[1], -q_small[2], -q_small[3]],
            quat_from_axis_angle([0.0, 0.0, 1.0], 45.0f32.to_radians()),
        ];
        let rep_q =
            evaluate_precision_port(&mesh, SkeletonConvention::LegacyUnreal, &[anim_bad], None);
        assert!(!rep_q.passed);
        assert!(rep_q.quat_flips > 0);
        assert!(rep_q.max_loop_seam_deg > 40.0);

        // 4. Bad barrel aim (< 0.90).
        let rep_b = evaluate_precision_port(
            &mesh,
            SkeletonConvention::LegacyUnreal,
            anim_slice,
            Some([0.0, 1.0, 0.0]),
        );
        assert!(!rep_b.passed);
        assert!(rep_b.barrel_dot.unwrap().abs() < 0.01);

        // 5. Edge stretch > 1.25 + triangle flip/collapse.
        let mut anim_stretch = anim_ok;
        anim_stretch.tracks[0].translations =
            vec![[0.0, 20.0, 0.0], [0.0, 50.0, 0.0], [0.0, 20.0, 0.0]];
        // Attach vertex 1 to pelvis while v0/v2 move +30 UU with l_hand.
        let mut mesh_stretch = mesh.clone();
        mesh_stretch.vertices[1].influences = vec![IrInfluence {
            bone: pelv as u32,
            weight: 1.0,
        }];
        let rep_s = evaluate_precision_port(
            &mesh_stretch,
            SkeletonConvention::LegacyUnreal,
            &[anim_stretch],
            None,
        );
        assert!(!rep_s.passed);
        assert!(rep_s.max_edge_stretch > 1.25);

        // 6. Triangle flip/inversion under animation (vertex crossover past opposite edge).
        let anim_flip = IrAnimSequence {
            name: "Move".into(),
            rate: 30.0,
            num_frames: 2,
            tracks: vec![IrBoneTrack {
                bone: l_hand,
                times: vec![0.0, 1.0 / 30.0],
                rotations: vec![QUAT_IDENTITY, QUAT_IDENTITY],
                translations: vec![[0.0, 20.0, 0.0], [0.0, 30.0, 0.0]],
                scales: Vec::new(),
            }],
            notifies: Vec::new(),
            curves: Vec::new(),
        };
        let mut mesh_flip = mesh;
        // Move vertex 0 across the v1-v2 edge (y=20) during animation by tying v1,v2 to pelvis.
        mesh_flip.vertices[1].influences = vec![IrInfluence {
            bone: pelv as u32,
            weight: 1.0,
        }];
        mesh_flip.vertices[2].influences = vec![IrInfluence {
            bone: pelv as u32,
            weight: 1.0,
        }];
        let rep_f = evaluate_precision_port(
            &mesh_flip,
            SkeletonConvention::LegacyUnreal,
            &[anim_flip],
            None,
        );
        assert!(!rep_f.passed);
        assert!(rep_f.flip_count > 0);

        let _ = MAT3_IDENTITY;
        let _ = vec3_len;
    }

    #[test]
    fn collapse_empty_dst_returns_none() {
        let src = build_biped_skeleton(90.0, 0.0, SkeletonConvention::LegacyUnreal);
        let empty_dst = IrSkeleton::new();
        let map = build_collapse_map(&src, &empty_dst);
        assert_eq!(map.map_bone(0), None);
        assert_eq!(map.map_bone(src.bones.len() - 1), None);
        assert_eq!(map.folded_bone_count(), 0);
    }

    #[test]
    fn rebind_normalizes_weights_before_lr_guard_and_applies_floor_z() {
        let src_skel = build_biped_skeleton(100.0, 0.0, SkeletonConvention::LegacyUnreal);
        let dst_skel = build_biped_skeleton(90.0, 0.0, SkeletonConvention::LegacyUnreal);
        let src_bind = eval_world_bind_transforms(&src_skel, SkeletonConvention::LegacyUnreal);

        let pelv = src_skel.bone_index("Bip01 Pelvis").unwrap() as u32;
        let l_hand = src_skel.bone_index("Bip01 L Hand").unwrap() as u32;
        let r_hand = src_skel.bone_index("Bip01 R Hand").unwrap() as u32;
        let foot_l = src_skel.bone_index("Bip01 L Foot").unwrap() as u32;

        let mut mesh = IrSkeletalMesh::new("norm_lr");
        mesh.skeleton = src_skel.clone();
        // Weights: 0.60 Center + 0.20 L + 0.20 R. Without normalizing before the L/R guard,
        // a 3-wedge seam group pools to 1.80 C + 0.60 L + 0.60 R (> 0.5!), triggering collapse to Pelvis,
        // whereas a 1-wedge vertex keeps (0.60, 0.20, 0.20). With pre-normalization, both match!
        let mixed_infs = vec![
            IrInfluence {
                bone: pelv,
                weight: 0.60,
            },
            IrInfluence {
                bone: l_hand,
                weight: 0.20,
            },
            IrInfluence {
                bone: r_hand,
                weight: 0.20,
            },
        ];
        let mut v_single = IrVertex::new([0.0, 0.0, 50.0], [0.0, 0.0]);
        v_single.influences = mixed_infs.clone();
        let single_idx = mesh.add_vertex(v_single) as usize;

        let mut seam_indices = Vec::new();
        for u in [0.1f32, 0.5, 0.9] {
            let mut v_seam = IrVertex::new([2.0, 0.0, 50.0], [u, 0.0]);
            v_seam.influences = mixed_infs.clone();
            seam_indices.push(mesh.add_vertex(v_seam) as usize);
        }
        // Foot anchor at Z=0 so bounds are non-degenerate.
        let fp = src_bind[foot_l as usize].1;
        let mut vf = IrVertex::new([fp[0], fp[1], 0.0], [0.0, 0.0]);
        vf.influences = vec![IrInfluence {
            bone: foot_l,
            weight: 1.0,
        }];
        mesh.add_vertex(vf);

        let opts = RebindOptions {
            target_floor_z: Some(-42.5),
            ..RebindOptions::default()
        };
        let res =
            rebind_mesh_to_skeleton(&mesh, &dst_skel, SkeletonConvention::LegacyUnreal, &opts)
                .unwrap();

        assert_eq!(
            res.mesh.vertices[single_idx].influences, res.mesh.vertices[seam_indices[0]].influences,
            "seam multiplicity altered L/R pruning behavior"
        );
        let min_z = res
            .mesh
            .vertices
            .iter()
            .map(|v| v.position[2])
            .fold(f32::INFINITY, f32::min);
        assert!(
            (min_z - (-42.5)).abs() < 1e-4,
            "target_floor_z not applied post-deformation: min_z={min_z}"
        );
    }

    #[test]
    fn rebind_spatial_hash_extreme_coords_does_not_overflow() {
        let mut mesh = IrSkeletalMesh::new("huge_coords");
        mesh.skeleton.add_bone(IrBone::new("Bip01", -1));
        for p in [
            [1e25f32, 0.0, 0.0],
            [1e25f32, 0.0, 0.0],
            [-1e25f32, 1e25f32, -1e25f32],
        ] {
            let mut v = IrVertex::new(p, [0.0, 0.0]);
            v.influences.push(IrInfluence {
                bone: 0,
                weight: 1.0,
            });
            mesh.add_vertex(v);
        }
        let groups = rebind::build_bind_weld_groups(&mesh, 1e-2).unwrap();
        assert_eq!(groups.len(), 2);
    }

    #[test]
    fn motion_fit_chained_roll_preserves_distal_pos_and_orient_and_aims_through_twist() {
        let src_skel = build_biped_skeleton(100.0, 30.0, SkeletonConvention::Standard);
        let mut dst_skel = IrSkeleton::new();
        let add_dst = |s: &mut IrSkeleton, name: &str, p: i32, t: [f32; 3], q: [f32; 4]| -> usize {
            let idx = s.bones.len();
            s.add_bone(make_bone(
                name,
                p,
                t,
                q,
                SkeletonConvention::LegacyUnreal,
                idx,
            ))
        };
        let q_id = QUAT_IDENTITY;
        let d_root = add_dst(&mut dst_skel, "b_Root", -1, [0.0, 0.0, 45.0], q_id);
        let d_pelv = add_dst(
            &mut dst_skel,
            "b_Hips",
            d_root as i32,
            [0.0, 0.0, 0.0],
            q_id,
        );
        let d_spine = add_dst(
            &mut dst_skel,
            "b_Spine",
            d_pelv as i32,
            [0.0, 0.0, 12.0],
            q_id,
        );
        let d_chest = add_dst(
            &mut dst_skel,
            "b_Spine2",
            d_spine as i32,
            [0.0, 0.0, 12.0],
            q_id,
        );
        let d_clav = add_dst(
            &mut dst_skel,
            "b_LeftClav",
            d_chest as i32,
            [0.0, 4.0, 7.0],
            q_id,
        );
        let d_ua = add_dst(
            &mut dst_skel,
            "b_LeftArm",
            d_clav as i32,
            [0.0, 8.0, 0.0],
            q_id,
        );
        // Chained upperarm twist between UpperArm and Forearm.
        let d_ua_tw = add_dst(
            &mut dst_skel,
            "upperarm_twist_01_l",
            d_ua as i32,
            [0.0, 8.0, 0.0],
            q_id,
        );
        let d_fa = add_dst(
            &mut dst_skel,
            "b_LeftForeArm",
            d_ua_tw as i32,
            [0.0, 8.0, 0.0],
            q_id,
        );
        // Chained forearm roll with non-identity bind rotation, with Hand directly under Roll!
        let q_roll_bind = quat_from_axis_angle([0.0, 1.0, 0.0], 0.25);
        let d_roll = add_dst(
            &mut dst_skel,
            "b_LeftArmRoll",
            d_fa as i32,
            [0.0, 8.0, 0.0],
            q_roll_bind,
        );
        let d_hand = add_dst(
            &mut dst_skel,
            "b_LeftHand",
            d_roll as i32,
            [0.0, 7.0, 0.0],
            quat_conj(q_roll_bind),
        );

        let src_l_ua = src_skel.bone_index("Bip01 L UpperArm").unwrap();
        let src_l_hand = src_skel.bone_index("Bip01 L Hand").unwrap();
        // Swing upperarm forward 45 deg around Z & raise 30 deg to T-pose; twist hand 80 deg around +Y.
        let q_ua_pose = quat_mul(
            quat_from_axis_angle([0.0, 0.0, 1.0], 45.0f32.to_radians()),
            quat_mul(
                quat_from_axis_angle([1.0, 0.0, 0.0], -30.0f32.to_radians()),
                src_skel.bones[src_l_ua].bind_rotation,
            ),
        );
        let src_anim = IrAnimSequence {
            name: "SwingAndTwist".into(),
            rate: 30.0,
            num_frames: 2,
            tracks: vec![
                IrBoneTrack {
                    bone: src_l_ua,
                    times: vec![0.0, 1.0 / 30.0],
                    rotations: vec![src_skel.bones[src_l_ua].bind_rotation, q_ua_pose],
                    translations: vec![src_skel.bones[src_l_ua].bind_translation; 2],
                    scales: Vec::new(),
                },
                IrBoneTrack {
                    bone: src_l_hand,
                    times: vec![0.0, 1.0 / 30.0],
                    rotations: vec![
                        QUAT_IDENTITY,
                        quat_from_axis_angle([0.0, 1.0, 0.0], 80.0f32.to_radians()),
                    ],
                    translations: vec![src_skel.bones[src_l_hand].bind_translation; 2],
                    scales: Vec::new(),
                },
            ],
            notifies: Vec::new(),
            curves: Vec::new(),
        };

        let ret_no_roll = retarget_animation_precision(
            &src_skel,
            SkeletonConvention::Standard,
            &src_anim,
            &dst_skel,
            SkeletonConvention::LegacyUnreal,
            &MotionFitOptions {
                distribute_twist_ratio: 0.0,
                enforce_loop_closure: false,
                target_convention: SkeletonConvention::LegacyUnreal,
            },
        );
        let ret_with_roll = retarget_animation_precision(
            &src_skel,
            SkeletonConvention::Standard,
            &src_anim,
            &dst_skel,
            SkeletonConvention::LegacyUnreal,
            &MotionFitOptions {
                distribute_twist_ratio: 0.5,
                enforce_loop_closure: false,
                target_convention: SkeletonConvention::LegacyUnreal,
            },
        );

        let pg0 = eval_world_frame_transforms(
            &dst_skel,
            &ret_no_roll,
            1,
            SkeletonConvention::LegacyUnreal,
        );
        let pg5 = eval_world_frame_transforms(
            &dst_skel,
            &ret_with_roll,
            1,
            SkeletonConvention::LegacyUnreal,
        );

        // Chained roll must preserve EXACT distal Hand world position AND orientation.
        assert!(
            vec3_dist(pg0[d_hand].1, pg5[d_hand].1) < 1e-4,
            "chained roll moved distal hand: {:?} vs {:?}",
            pg0[d_hand].1,
            pg5[d_hand].1
        );
        assert!(
            quat_angle_deg(mat3_to_quat(&pg0[d_hand].0), mat3_to_quat(&pg5[d_hand].0)) < 1e-3,
            "chained roll altered distal hand orientation"
        );
        // Verify roll bone actually received non-trivial twist (~40 deg) relative to its bind rotation.
        let roll_loc0 = stored_to_local_quat(
            ret_no_roll.tracks[d_roll].rotations[1],
            d_roll,
            SkeletonConvention::LegacyUnreal,
        );
        let roll_loc5 = stored_to_local_quat(
            ret_with_roll.tracks[d_roll].rotations[1],
            d_roll,
            SkeletonConvention::LegacyUnreal,
        );
        let roll_delta_deg = quat_angle_deg(roll_loc0, roll_loc5);
        assert!(
            (roll_delta_deg - 40.0).abs() < 2.0,
            "expected ~40 deg roll on chained bone, got {roll_delta_deg:.2}"
        );

        // Verify UpperArm aimed through `upperarm_twist_01_l` toward Forearm along source's swung direction.
        let src_pose =
            eval_world_frame_transforms(&src_skel, &src_anim, 1, SkeletonConvention::Standard);
        let src_fa = src_skel.bone_index("Bip01 L Forearm").unwrap();
        let src_dir = vec3_normalize([
            src_pose[src_fa].1[0] - src_pose[src_l_ua].1[0],
            src_pose[src_fa].1[1] - src_pose[src_l_ua].1[1],
            src_pose[src_fa].1[2] - src_pose[src_l_ua].1[2],
        ])
        .unwrap();
        let dst_dir = vec3_normalize([
            pg5[d_fa].1[0] - pg5[d_ua].1[0],
            pg5[d_fa].1[1] - pg5[d_ua].1[1],
            pg5[d_fa].1[2] - pg5[d_ua].1[2],
        ])
        .unwrap();
        assert!(
            vec3_dot(src_dir, dst_dir) > 0.99,
            "UpperArm did not aim through intermediate twist child: dot={}",
            vec3_dot(src_dir, dst_dir)
        );
    }

    #[test]
    fn motion_fit_skips_off_axis_chained_roll_and_caps_huge_frames() {
        let src_skel = build_biped_skeleton(100.0, 0.0, SkeletonConvention::Standard);
        let mut dst_skel = IrSkeleton::new();
        let add_dst = |s: &mut IrSkeleton, name: &str, p: i32, t: [f32; 3]| -> usize {
            let idx = s.bones.len();
            s.add_bone(make_bone(
                name,
                p,
                t,
                QUAT_IDENTITY,
                SkeletonConvention::LegacyUnreal,
                idx,
            ))
        };
        let d_root = add_dst(&mut dst_skel, "b_Root", -1, [0.0, 0.0, 50.0]);
        let d_pelv = add_dst(&mut dst_skel, "b_Hips", d_root as i32, [0.0, 0.0, 0.0]);
        let d_spine = add_dst(&mut dst_skel, "b_Spine", d_pelv as i32, [0.0, 0.0, 10.0]);
        let d_chest = add_dst(&mut dst_skel, "b_Spine2", d_spine as i32, [0.0, 0.0, 12.0]);
        let d_lclav = add_dst(&mut dst_skel, "b_LeftClav", d_chest as i32, [0.0, 4.0, 8.0]);
        let d_lua = add_dst(&mut dst_skel, "b_LeftArm", d_lclav as i32, [0.0, 8.0, 0.0]);
        let d_fa = add_dst(
            &mut dst_skel,
            "b_LeftForeArm",
            d_lua as i32,
            [0.0, 16.0, 0.0],
        );
        // Off-axis roll bone (+5 in Z) chained before Hand (-5 in Z): twisting would swing Hand!
        let d_roll = add_dst(&mut dst_skel, "b_LeftArmRoll", d_fa as i32, [0.0, 8.0, 5.0]);
        let d_hand = add_dst(&mut dst_skel, "b_LeftHand", d_roll as i32, [0.0, 7.0, -5.0]);
        let d_rclav = add_dst(
            &mut dst_skel,
            "b_RightClav",
            d_chest as i32,
            [0.0, -4.0, 8.0],
        );
        let d_rua = add_dst(
            &mut dst_skel,
            "b_RightArm",
            d_rclav as i32,
            [0.0, -8.0, 0.0],
        );
        let d_rfa = add_dst(
            &mut dst_skel,
            "b_RightForeArm",
            d_rua as i32,
            [0.0, -16.0, 0.0],
        );
        let _d_rhand = add_dst(
            &mut dst_skel,
            "b_RightHand",
            d_rfa as i32,
            [0.0, -15.0, 0.0],
        );
        let _d_lt = add_dst(
            &mut dst_skel,
            "b_LeftLegUpper",
            d_pelv as i32,
            [0.0, 9.0, -4.0],
        );
        let _d_rt = add_dst(
            &mut dst_skel,
            "b_RightLegUpper",
            d_pelv as i32,
            [0.0, -9.0, -4.0],
        );

        let src_l_hand = src_skel.bone_index("Bip01 L Hand").unwrap();
        let src_anim = IrAnimSequence {
            name: "Twist".into(),
            rate: 30.0,
            num_frames: 2,
            tracks: vec![IrBoneTrack {
                bone: src_l_hand,
                times: vec![0.0, 1.0 / 30.0],
                rotations: vec![
                    QUAT_IDENTITY,
                    quat_from_axis_angle([0.0, 1.0, 0.0], 80.0f32.to_radians()),
                ],
                translations: vec![src_skel.bones[src_l_hand].bind_translation; 2],
                scales: Vec::new(),
            }],
            notifies: Vec::new(),
            curves: Vec::new(),
        };

        let ret = retarget_animation_precision(
            &src_skel,
            SkeletonConvention::Standard,
            &src_anim,
            &dst_skel,
            SkeletonConvention::LegacyUnreal,
            &MotionFitOptions::default(),
        );
        // Off-axis roll chain must be skipped (roll bone keeps bind identity).
        assert!(quat_angle_deg(ret.tracks[d_roll].rotations[1], QUAT_IDENTITY) < 1e-3);
        let pg = eval_world_frame_transforms(&dst_skel, &ret, 1, SkeletonConvention::LegacyUnreal);
        let bind_g = eval_world_bind_transforms(&dst_skel, SkeletonConvention::LegacyUnreal);
        assert!(vec3_dist(pg[d_hand].1, bind_g[d_hand].1) < 1e-4);
        assert!(
            quat_angle_deg(
                mat3_to_quat(&pg[d_hand].0),
                quat_from_axis_angle([0.0, 1.0, 0.0], 80.0f32.to_radians()),
            ) < 1e-2
        );

        // Allocation cap: malformed i32::MAX frames must return cleanly without OOM.
        let mut huge_anim = src_anim;
        huge_anim.num_frames = i32::MAX;
        let ret_huge = retarget_animation_precision(
            &src_skel,
            SkeletonConvention::Standard,
            &huge_anim,
            &dst_skel,
            SkeletonConvention::LegacyUnreal,
            &MotionFitOptions::default(),
        );
        assert!(ret_huge.tracks.is_empty());
    }

    #[test]
    fn gate_rejects_parent_cycles_but_allows_child_before_parent() {
        let mut mesh = weighted_triangle(0);
        mesh.skeleton.add_bone(IrBone::new("child", 1));
        mesh.skeleton.add_bone(IrBone::new("root", -1));

        let conv = SkeletonConvention::Standard;
        let valid = evaluate_precision_port(&mesh, conv, &[], None);
        assert!(valid.passed, "{:?}", valid.notes);

        for parent in [1, 0] {
            mesh.skeleton.bones[1].parent = parent;
            let report = evaluate_precision_port(&mesh, conv, &[], None);
            assert!(!report.passed, "root parent {parent} should fail");
            assert_eq!(report.invalid_data_count, 1);
        }
    }

    #[test]
    fn gate_catches_corrupted_weights_and_fails_closed_on_invalid_inputs() {
        let mut skel = IrSkeleton::new();
        let pelv = skel.add_bone(make_bone(
            "Bip01 Pelvis",
            -1,
            [0.0, 0.0, 50.0],
            QUAT_IDENTITY,
            SkeletonConvention::LegacyUnreal,
            0,
        ));
        let l_hand = skel.add_bone(make_bone(
            "Bip01 L Hand",
            pelv as i32,
            [0.0, 20.0, 0.0],
            QUAT_IDENTITY,
            SkeletonConvention::LegacyUnreal,
            1,
        ));

        // 2x10 quad strip (20 triangles) bound cleanly to `l_hand`.
        let mut mesh = IrSkeletalMesh::new("strip");
        mesh.skeleton = skel.clone();
        for row in 0..=10 {
            for col in 0..=1 {
                let mut v = IrVertex::new(
                    [col as f32 * 2.0, 20.0 + row as f32 * 1.0, 50.0],
                    [0.0, 0.0],
                );
                v.influences.push(IrInfluence {
                    bone: l_hand as u32,
                    weight: 1.0,
                });
                mesh.add_vertex(v);
            }
        }
        for row in 0..10u32 {
            let r0 = row * 2;
            let r1 = (row + 1) * 2;
            mesh.indices
                .extend_from_slice(&[r0, r0 + 1, r1, r0 + 1, r1 + 1, r1]);
        }

        let anim = IrAnimSequence {
            name: "Move".into(),
            rate: 30.0,
            num_frames: 2,
            tracks: vec![IrBoneTrack {
                bone: l_hand,
                times: vec![0.0, 1.0 / 30.0],
                rotations: vec![QUAT_IDENTITY, QUAT_IDENTITY],
                translations: vec![[0.0, 20.0, 0.0], [0.0, 40.0, 0.0]],
                scales: Vec::new(),
            }],
            notifies: Vec::new(),
            curves: Vec::new(),
        };

        let anim_slice = std::slice::from_ref(&anim);
        let rep_clean =
            evaluate_precision_port(&mesh, SkeletonConvention::LegacyUnreal, anim_slice, None);
        assert!(
            rep_clean.passed,
            "expected clean strip pass: {:?}",
            rep_clean.notes
        );

        // Corrupt 2 interior vertices onto Center `pelv` (zero cross-limb violation, clean bind pose!)
        // so animated p99 stretch & flipped area exceed stock-calibrated thresholds.
        let mut mesh_corrupt = mesh.clone();
        mesh_corrupt.vertices[10].influences = vec![IrInfluence {
            bone: pelv as u32,
            weight: 1.0,
        }];
        mesh_corrupt.vertices[11].influences = vec![IrInfluence {
            bone: pelv as u32,
            weight: 1.0,
        }];
        let rep_corrupt = evaluate_precision_port(
            &mesh_corrupt,
            SkeletonConvention::LegacyUnreal,
            anim_slice,
            None,
        );
        assert_eq!(rep_corrupt.bind_flip_count, 0);
        assert!(rep_corrupt.bind_max_edge_stretch <= 1.001);
        assert_eq!(rep_corrupt.cross_limb_violations, 0);
        assert!(
            !rep_corrupt.passed,
            "corrupted weights should fail animated gate"
        );

        // Fail-closed checks on malformed inputs:
        // 1. Non-finite vertex coordinate
        let mut m_nan = mesh.clone();
        m_nan.vertices[0].position[0] = f32::NAN;
        let r = evaluate_precision_port(&m_nan, SkeletonConvention::LegacyUnreal, &[], None);
        assert!(!r.passed && r.invalid_data_count > 0);

        // 2. Negative weight
        let mut m_neg = mesh.clone();
        m_neg.vertices[0].influences[0].weight = -0.25;
        let r = evaluate_precision_port(&m_neg, SkeletonConvention::LegacyUnreal, &[], None);
        assert!(!r.passed && r.invalid_data_count > 0);

        // 3. OOB bone index
        let mut m_oob_bone = mesh.clone();
        m_oob_bone.vertices[0].influences[0].bone = 99;
        let r = evaluate_precision_port(&m_oob_bone, SkeletonConvention::LegacyUnreal, &[], None);
        assert!(!r.passed && r.invalid_data_count > 0);

        // 4. OOB triangle index
        let mut m_oob_tri = mesh.clone();
        m_oob_tri.indices[0] = 999;
        let r = evaluate_precision_port(&m_oob_tri, SkeletonConvention::LegacyUnreal, &[], None);
        assert!(!r.passed && r.invalid_data_count > 0);

        // 5. Reflected bone (det < 0 via negative bind_scale)
        let mut m_ref = mesh.clone();
        m_ref.skeleton.bones[0].bind_scale = [-1.0, 1.0, 1.0];
        let r = evaluate_precision_port(&m_ref, SkeletonConvention::LegacyUnreal, &[], None);
        assert!(!r.passed && r.reflected_bone_count > 0);

        // 6. Non-finite bone rotation
        let mut m_bad_q = mesh.clone();
        m_bad_q.skeleton.bones[0].bind_rotation[0] = f32::NAN;
        let r = evaluate_precision_port(&m_bad_q, SkeletonConvention::LegacyUnreal, &[], None);
        assert!(!r.passed && r.invalid_data_count > 0);

        // 7. Weld-group computation failure fails closed (invalid_data_count > 0)
        let bad_opts = PrecisionGateOptions {
            weld_eps: f32::NAN,
            ..PrecisionGateOptions::default()
        };
        let r = evaluate_precision_port_with_options(
            &mesh,
            SkeletonConvention::LegacyUnreal,
            &[],
            &bad_opts,
        );
        assert!(!r.passed && r.invalid_data_count > 0);
    }

    #[test]
    fn solve_two_bone_limb_ik_hits_target_preserves_lengths_and_distributes_roll() {
        // Build two rigs:
        // (1) Chained roll (`UpperArm -> Forearm -> ForearmRoll -> Hand`)
        // (2) Sibling roll (`UpperArm -> Forearm -> {ForearmRoll, Hand}`)
        // Both in LegacyUnreal convention with pre-existing wrist twist so roll distribution runs.
        for chained in [true, false] {
            let mut skel = IrSkeleton::new();
            let add_b =
                |s: &mut IrSkeleton, name: &str, p: i32, t: [f32; 3], q: [f32; 4]| -> usize {
                    let idx = s.bones.len();
                    s.add_bone(make_bone(
                        name,
                        p,
                        t,
                        q,
                        SkeletonConvention::LegacyUnreal,
                        idx,
                    ))
                };
            let q_id = QUAT_IDENTITY;
            let root = add_b(&mut skel, "b_Hips", -1, [0.0, 0.0, 50.0], q_id);
            let clav = add_b(&mut skel, "b_LeftClav", root as i32, [0.0, 4.0, 30.0], q_id);
            let ua = add_b(&mut skel, "b_LeftArm", clav as i32, [0.0, 8.0, 0.0], q_id);
            let fa = add_b(
                &mut skel,
                "b_LeftForeArm",
                ua as i32,
                [0.0, 16.0, 0.0],
                q_id,
            );
            let roll = add_b(&mut skel, "b_LeftArmRoll", fa as i32, [0.0, 8.0, 0.0], q_id);
            let hand_parent = if chained { roll as i32 } else { fa as i32 };
            let hand_t = if chained {
                [0.0, 7.0, 0.0]
            } else {
                [0.0, 15.0, 0.0]
            };
            let q_wrist_twist = quat_from_axis_angle([0.0, 1.0, 0.0], 70.0f32.to_radians());
            let hand = add_b(&mut skel, "b_LeftHand", hand_parent, hand_t, q_id);

            let bind_g = eval_world_bind_transforms(&skel, SkeletonConvention::LegacyUnreal);
            let l1_bind = vec3_dist(bind_g[fa].1, bind_g[ua].1);
            let l2_bind = vec3_dist(bind_g[hand].1, bind_g[fa].1);

            let mut locals: Vec<([f32; 4], [f32; 3])> = skel
                .bones
                .iter()
                .map(|b| (b.bind_rotation, b.bind_translation))
                .collect();
            locals[hand].0 =
                local_to_stored_quat(q_wrist_twist, hand, SkeletonConvention::LegacyUnreal);

            // Case A: Collinear straight bind arm -> relies on fallback pole `[0, 0, -1]` (elbow down/back)
            // Reachable target in front of body (`+X`, `+Y`, slightly lower).
            let target_a = [
                bind_g[ua].1[0] + 18.0,
                bind_g[ua].1[1] + 10.0,
                bind_g[ua].1[2] - 6.0,
            ];
            let err_a = solve_two_bone_limb_ik(
                &skel,
                SkeletonConvention::LegacyUnreal,
                &mut locals,
                ua,
                fa,
                hand,
                target_a,
                Some([-1.0, 0.0, -1.0]),
                0.5,
            );
            assert!(
                err_a < 1e-2,
                "chained={chained}: end-effector missed target_a by {err_a:.5} UU"
            );

            let g_a = convention::eval_world_transforms_with_locals(
                &skel,
                Some(&locals),
                SkeletonConvention::LegacyUnreal,
            );
            let l1_a = vec3_dist(g_a[fa].1, g_a[ua].1);
            let l2_a = vec3_dist(g_a[hand].1, g_a[fa].1);
            assert!(
                (l1_a - l1_bind).abs() < 1e-4 && (l2_a - l2_bind).abs() < 1e-4,
                "chained={chained}: bone lengths drifted: ({l1_a}, {l2_a}) vs ({l1_bind}, {l2_bind})"
            );
            // Verify roll bone received ~35 deg (50% of 70 deg wrist twist) while keeping exact hand position.
            let roll_loc =
                stored_to_local_quat(locals[roll].0, roll, SkeletonConvention::LegacyUnreal);
            let (_, _, roll_ang) = decompose_swing_twist(roll_loc, [0.0, 1.0, 0.0]);
            assert!(
                (roll_ang.to_degrees() - 35.0).abs() < 1.5,
                "chained={chained}: expected ~35 deg roll twist, got {:.2}",
                roll_ang.to_degrees()
            );

            // Case B: Bent arm (from Case A) solving to a new target with `fallback_pole_world = None`
            // preserves existing bend plane `(P_mid - P_root) x (P_end - P_root)`.
            let target_b = [g_a[ua].1[0] + 22.0, g_a[ua].1[1] + 5.0, g_a[ua].1[2] - 2.0];
            let err_b = solve_two_bone_limb_ik(
                &skel,
                SkeletonConvention::LegacyUnreal,
                &mut locals,
                ua,
                fa,
                hand,
                target_b,
                None,
                0.5,
            );
            assert!(
                err_b < 1e-2,
                "chained={chained}: missed target_b by {err_b:.5}"
            );

            let g_b = convention::eval_world_transforms_with_locals(
                &skel,
                Some(&locals),
                SkeletonConvention::LegacyUnreal,
            );
            let l1_b = vec3_dist(g_b[fa].1, g_b[ua].1);
            let l2_b = vec3_dist(g_b[hand].1, g_b[fa].1);
            assert!(
                (l1_b - l1_bind).abs() < 1e-4 && (l2_b - l2_bind).abs() < 1e-4,
                "chained={chained}: Case B lengths drifted"
            );

            // Case C: Over-extended unreachable target clamps cleanly to `(L1 + L2) * 0.999` without stretching.
            let far_target = [g_b[ua].1[0] + 100.0, g_b[ua].1[1], g_b[ua].1[2]];
            let _ = solve_two_bone_limb_ik(
                &skel,
                SkeletonConvention::LegacyUnreal,
                &mut locals,
                ua,
                fa,
                hand,
                far_target,
                None,
                0.5,
            );
            let g_c = convention::eval_world_transforms_with_locals(
                &skel,
                Some(&locals),
                SkeletonConvention::LegacyUnreal,
            );
            let d_c = vec3_dist(g_c[hand].1, g_b[ua].1);
            assert!(
                (d_c - (l1_bind + l2_bind) * 0.999).abs() < 1e-2,
                "chained={chained}: clamped reach {d_c} vs expected {}",
                (l1_bind + l2_bind) * 0.999
            );
            assert!(
                (vec3_dist(g_c[fa].1, g_c[ua].1) - l1_bind).abs() < 1e-4
                    && (vec3_dist(g_c[hand].1, g_c[fa].1) - l2_bind).abs() < 1e-4,
                "chained={chained}: Case C bone lengths stretched"
            );
        }

        // Case D: Digitigrade leg (`Thigh -> Calf -> LegCannon -> Foot`): solving
        // `(Thigh, Calf, Foot)` hits target, keeps `L1 = |Calf - Thigh|` and `L2 = |Foot - Calf|`
        // constant, and preserves `LegCannon` local orientation relative to `Calf`.
        let mut leg_skel = IrSkeleton::new();
        let add_leg = |s: &mut IrSkeleton, name: &str, p: i32, t: [f32; 3]| -> usize {
            let idx = s.bones.len();
            s.add_bone(make_bone(
                name,
                p,
                t,
                QUAT_IDENTITY,
                SkeletonConvention::LegacyUnreal,
                idx,
            ))
        };
        let pelvis = add_leg(&mut leg_skel, "b_Hips", -1, [0.0, 0.0, 50.0]);
        let thigh = add_leg(
            &mut leg_skel,
            "b_LeftThigh",
            pelvis as i32,
            [0.0, 9.0, -4.0],
        );
        let calf = add_leg(&mut leg_skel, "b_LeftCalf", thigh as i32, [4.0, 0.0, -18.0]);
        let cannon = add_leg(
            &mut leg_skel,
            "b_LeftLegCannon",
            calf as i32,
            [-8.0, 0.0, -14.0],
        );
        let foot = add_leg(
            &mut leg_skel,
            "b_LeftFoot",
            cannon as i32,
            [6.0, 0.0, -10.0],
        );

        let leg_bind = eval_world_bind_transforms(&leg_skel, SkeletonConvention::LegacyUnreal);
        let l1_leg = vec3_dist(leg_bind[calf].1, leg_bind[thigh].1);
        let l2_leg = vec3_dist(leg_bind[foot].1, leg_bind[calf].1);
        let mut leg_locals: Vec<([f32; 4], [f32; 3])> = leg_skel
            .bones
            .iter()
            .map(|b| (b.bind_rotation, b.bind_translation))
            .collect();
        let cannon_rot_before = leg_locals[cannon].0;
        let foot_target = [
            leg_bind[thigh].1[0] + 18.0,
            leg_bind[thigh].1[1],
            leg_bind[thigh].1[2] - 24.0,
        ];
        let err_leg = solve_two_bone_limb_ik(
            &leg_skel,
            SkeletonConvention::LegacyUnreal,
            &mut leg_locals,
            thigh,
            calf,
            foot,
            foot_target,
            Some([1.0, 0.0, 0.0]),
            0.5,
        );
        assert!(
            err_leg < 1e-2,
            "digitigrade leg missed target by {err_leg:.5}"
        );
        let g_leg = convention::eval_world_transforms_with_locals(
            &leg_skel,
            Some(&leg_locals),
            SkeletonConvention::LegacyUnreal,
        );
        assert!((vec3_dist(g_leg[calf].1, g_leg[thigh].1) - l1_leg).abs() < 1e-4);
        assert!((vec3_dist(g_leg[foot].1, g_leg[calf].1) - l2_leg).abs() < 1e-4);
        assert!(quat_angle_deg(leg_locals[cannon].0, cannon_rot_before) < 1e-4);

        // Case E: Parallel pole hint (`hint || target_dir`) and root-coincident target must stay
        // finite and preserve exact segment lengths without NaNs.
        let root_p = g_leg[thigh].1;
        let parallel_target = [root_p[0] + 10.0, root_p[1] + 10.0, root_p[2] + 10.0];
        let err_par = solve_two_bone_limb_ik(
            &leg_skel,
            SkeletonConvention::LegacyUnreal,
            &mut leg_locals,
            thigh,
            calf,
            foot,
            parallel_target,
            Some([10.0, 10.0, 10.0]),
            0.5,
        );
        assert!(err_par.is_finite() && err_par < 1e-2, "err_par={err_par}");
        let err_zero = solve_two_bone_limb_ik(
            &leg_skel,
            SkeletonConvention::LegacyUnreal,
            &mut leg_locals,
            thigh,
            calf,
            foot,
            root_p,
            None,
            0.5,
        );
        assert!(err_zero.is_finite());
        let g_zero = convention::eval_world_transforms_with_locals(
            &leg_skel,
            Some(&leg_locals),
            SkeletonConvention::LegacyUnreal,
        );
        assert!((vec3_dist(g_zero[calf].1, g_zero[thigh].1) - l1_leg).abs() < 1e-4);
        assert!((vec3_dist(g_zero[foot].1, g_zero[calf].1) - l2_leg).abs() < 1e-4);
    }

    #[test]
    fn weld_mesh_seam_positions_closes_micro_seams_to_zero() {
        let mut mesh = IrSkeletalMesh::new("seam_weld_test");
        mesh.skeleton.add_bone(IrBone::new("Bip01 Pelvis", -1));
        let make_v = |p: [f32; 3]| IrVertex {
            position: p,
            normal: [0.0, 0.0, 1.0],
            uv: [0.0, 0.0],
            influences: vec![IrInfluence {
                bone: 0,
                weight: 1.0,
            }],
        };
        mesh.vertices = vec![
            make_v([1.0, 2.0, 3.0]),
            make_v([1.0 + 9e-5, 2.0, 3.0]),
            make_v([10.0, 0.0, 0.0]),
        ];
        let welded = weld_mesh_seam_positions(&mut mesh, 1e-4).expect("weld seam positions");
        assert_eq!(welded, 1);
        assert_eq!(mesh.vertices[0].position, mesh.vertices[1].position);
        assert!(vec3_dist(mesh.vertices[0].position, mesh.vertices[2].position) > 5.0);
    }
}
