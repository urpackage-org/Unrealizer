// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Vertex Animation -> Skeletal Animation conversion engine.
//!
//! Converts UE1 vertex-animated meshes (`IrSkeletalMesh` with `vertices` +
//! `morph_targets` + `morph_sequences` + optional `weapon_triangle_frames`) into
//! true rigged [`IrCharacter`]s with clean skeletons, normalized skin weights,
//! and per-sequence [`crate::ir::IrAnimSequence`] bone tracks.

pub mod auto_rig;
pub mod metrics;
pub mod procrustes;
pub mod ref_fit;
pub mod ssdr;
pub mod weld;

/// Adapt the legacy track solver to Standard IR at its output boundary.
#[path = "."]
pub mod tracks {
    use super::{
        ref_fit, weld, IrCharacter, IrSkeletalMesh, SkeletalBakePreset, VertexToSkeletalOptions,
    };

    #[path = "tracks.rs"]
    mod legacy;

    // The solver evaluates its own conjugated locals when computing lossless
    // morph residuals. Keep that FK private to the solver.
    mod procrustes {
        pub(super) use super::super::procrustes::*;
        use crate::ir::IrSkeleton;

        pub(super) fn eval_fk(
            skeleton: &IrSkeleton,
            locals: Option<&[([f32; 4], [f32; 3])]>,
        ) -> Vec<Transform3> {
            eval_fk_with_convention(skeleton, locals, true)
        }
    }

    /// Build the character and return unconjugated bind and track rotations.
    pub fn build_character(
        orig_mesh: &IrSkeletalMesh,
        welded: &weld::WeldedMesh,
        rig: &mut ref_fit::RigTransferOutput,
        opts: &VertexToSkeletalOptions,
    ) -> IrCharacter {
        let mut character = legacy::build_character(orig_mesh, welded, rig, opts);
        // Undo the solver's index-based encoding, including any extra roots.
        for skeleton in [
            &mut rig.skeleton,
            &mut character.skeleton,
            &mut character.mesh.skeleton,
        ] {
            for bone in skeleton.bones.iter_mut().skip(1) {
                bone.bind_rotation = procrustes::quat_conj(bone.bind_rotation);
            }
        }
        for sequence in &mut character.animations {
            for track in &mut sequence.tracks {
                if track.bone > 0 {
                    for q in &mut track.rotations {
                        *q = procrustes::quat_conj(*q);
                    }
                }
            }
        }
        character
    }
}

pub use auto_rig::AutoArchetype;
pub use metrics::{evaluate_against_oracle, OracleComparison, SkeletalBakeReport};

use crate::error::{ParseError, Result};
use crate::ir::{IrCharacter, IrSkeletalMesh};

/// Conversion fidelity / structural preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkeletalBakePreset {
    /// Constant bone lengths, pure rotations on non-root bones, `<= 4` weights
    /// per vertex, zero morph targets. Suitable for UT2004, ragdolls, IK, and
    /// animation retargeting.
    GameReady,
    /// SSDR with bounded adaptive `Aux_*` helper bones and full rigid `(R, t)`
    /// per bone per frame, zero morph targets.
    HighFidelity,
    /// Skeletal bones carry the rigid/articulated motion plus sparse residual
    /// `IrMorphTarget` deltas on non-rigid frames (`max_error > threshold`).
    Lossless,
}

/// Configuration for [`bake_with_reference_rig`] and [`bake_character_with_reference_rig`].
#[derive(Debug, Clone)]
pub struct VertexToSkeletalOptions {
    pub preset: SkeletalBakePreset,
    /// Optional cap on total bones (used for `Aux_*` spawning in
    /// `HighFidelity` / `Lossless`).
    pub max_bones: Option<usize>,
    /// Maximum bone influences per vertex (4 for UE2/glTF, up to 8 for UE4/5).
    pub max_influences: usize,
    /// Keep exact bind-pose bone lengths via hierarchical joint-pinned solve
    /// (`true` for `GameReady`, `false` for `HighFidelity` / `Lossless`).
    pub rigid_bone_lengths: bool,
    /// Per-frame max-vertex-error threshold (UU) above which `Lossless` emits
    /// a sparse residual `IrMorphTarget`.
    pub residual_threshold_uu: f32,
    /// Reference rig used in Mode 1 (`bake_with_reference_rig`).
    pub reference_rig: Option<IrCharacter>,
    /// Mode 1: inpaint the weights of vertices without a trustworthy match
    /// on the reference rig instead of keeping the nearest point's weights
    /// ([`crate::convert::weight_transfer`]). Off by default; in testing.
    pub weight_inpainting: bool,
}

impl VertexToSkeletalOptions {
    /// Construct preset defaults matching [`SkeletalBakePreset`].
    pub fn for_preset(preset: SkeletalBakePreset) -> Self {
        match preset {
            SkeletalBakePreset::GameReady => Self {
                preset,
                max_bones: None,
                max_influences: 4,
                rigid_bone_lengths: true,
                residual_threshold_uu: 0.05,
                reference_rig: None,
                weight_inpainting: false,
            },
            SkeletalBakePreset::HighFidelity | SkeletalBakePreset::Lossless => Self {
                preset,
                max_bones: None,
                max_influences: 4,
                rigid_bone_lengths: false,
                residual_threshold_uu: 0.05,
                reference_rig: None,
                weight_inpainting: false,
            },
        }
    }
}

impl Default for VertexToSkeletalOptions {
    fn default() -> Self {
        Self::for_preset(SkeletalBakePreset::GameReady)
    }
}

/// Convert a vertex-animated [`IrSkeletalMesh`] into a rigged [`IrCharacter`]
/// using `opts.reference_rig` (Mode 1), preserving every sequence in
/// `mesh.morph_sequences` and solving `Bone_weapon` from
/// `mesh.weapon_triangle_frames` when present.
pub fn bake_with_reference_rig(
    mesh: &IrSkeletalMesh,
    opts: &VertexToSkeletalOptions,
) -> Result<(IrCharacter, SkeletalBakeReport)> {
    let ref_char = opts
        .reference_rig
        .as_ref()
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: "bake_with_reference_rig requires opts.reference_rig to be set".into(),
        })?;

    let welded = weld::WeldedMesh::from_mesh(mesh)?;
    let mut rig = ref_fit::fit_with_reference_rig(&welded, &ref_char.mesh, opts)?;
    let aux_count = ssdr::optimize_ssdr(&welded, &mut rig, opts);
    let character = tracks::build_character(mesh, &welded, &mut rig, opts);
    let report = metrics::evaluate_bake_report(mesh, &welded, &character, &rig, aux_count);

    Ok((character, report))
}

/// Convenience wrapper around [`bake_with_reference_rig`] for an [`IrCharacter`],
/// preserving `character.name` and `character.source`.
pub fn bake_character_with_reference_rig(
    character: &IrCharacter,
    opts: &VertexToSkeletalOptions,
) -> Result<(IrCharacter, SkeletalBakeReport)> {
    let (mut baked, report) = bake_with_reference_rig(&character.mesh, opts)?;
    baked.name = character.name.clone();
    baked.source = character.source.clone();
    Ok((baked, report))
}

/// Convert any vertex-animated [`IrSkeletalMesh`] into a rigged [`IrCharacter`],
/// automatically selecting Mode 1 when `opts.reference_rig` is supplied or
/// Mode 2 (blind automatic rigging, no reference skeleton needed) when `None`.
pub fn bake_vertex_to_skeletal(
    mesh: &IrSkeletalMesh,
    opts: &VertexToSkeletalOptions,
) -> Result<(IrCharacter, SkeletalBakeReport)> {
    if opts.reference_rig.is_some() {
        return bake_with_reference_rig(mesh, opts);
    }

    let welded = weld::WeldedMesh::from_mesh(mesh)?;
    let mut rig = auto_rig::fit_automatic(&welded, opts)?;
    let aux_count = ssdr::optimize_ssdr(&welded, &mut rig, opts);
    let character = tracks::build_character(mesh, &welded, &mut rig, opts);
    let report = metrics::evaluate_bake_report(mesh, &welded, &character, &rig, aux_count);

    Ok((character, report))
}

/// Convenience wrapper around [`bake_vertex_to_skeletal`] for an [`IrCharacter`],
/// preserving `character.name` and `character.source`.
pub fn bake_character_vertex_to_skeletal(
    character: &IrCharacter,
    opts: &VertexToSkeletalOptions,
) -> Result<(IrCharacter, SkeletalBakeReport)> {
    let (mut baked, report) = bake_vertex_to_skeletal(&character.mesh, opts)?;
    baked.name = character.name.clone();
    baked.source = character.source.clone();
    Ok((baked, report))
}

#[cfg(test)]
mod tests {
    use super::procrustes::{
        eval_fk, fit_rigid_horn, mat3_det, mat3_mul_vec, solve_joint_center, Transform3,
        MAT3_IDENTITY,
    };
    use super::*;
    use crate::ir::{
        IrBone, IrInfluence, IrMeshMaterial, IrMeshSection, IrMorphSequence, IrMorphTarget,
        IrSkeleton, IrVertex,
    };

    fn rot_z(deg: f32) -> [[f32; 3]; 3] {
        let (s, c) = deg.to_radians().sin_cos();
        [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]]
    }

    fn rot_y(deg: f32) -> [[f32; 3]; 3] {
        let (s, c) = deg.to_radians().sin_cos();
        [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]]
    }

    #[test]
    fn horn_procrustes_recovers_exact_rotation_and_handles_degenerates() {
        let src = vec![
            [0.0, 0.0, 0.0],
            [10.0, 0.0, 0.0],
            [0.0, 8.0, 0.0],
            [0.0, 0.0, 6.0],
            [5.0, 3.0, 2.0],
        ];
        let r_true = rot_z(37.0);
        let t_true = [12.0, -4.5, 9.25];
        let dst: Vec<[f32; 3]> = src
            .iter()
            .map(|&p| {
                let rp = mat3_mul_vec(&r_true, p);
                [rp[0] + t_true[0], rp[1] + t_true[1], rp[2] + t_true[2]]
            })
            .collect();
        let w = vec![1.0; src.len()];
        let (r_fit, t_fit) = fit_rigid_horn(&src, &dst, &w);
        assert!((mat3_det(&r_fit) - 1.0).abs() < 1e-5);
        for r in 0..3 {
            assert!((t_fit[r] - t_true[r]).abs() < 1e-4, "t[{r}] mismatch");
            for c in 0..3 {
                assert!(
                    (r_fit[r][c] - r_true[r][c]).abs() < 1e-4,
                    "R[{r}][{c}] mismatch"
                );
            }
        }

        // Degenerate coincident input must not produce NaN.
        let deg_src = vec![[1.0, 2.0, 3.0], [1.0, 2.0, 3.0]];
        let deg_dst = vec![[4.0, 5.0, 6.0], [4.0, 5.0, 6.0]];
        let (r_deg, t_deg) = fit_rigid_horn(&deg_src, &deg_dst, &[1.0, 1.0]);
        assert!((mat3_det(&r_deg) - 1.0).abs() < 1e-5);
        assert!((t_deg[0] - 3.0).abs() < 1e-4);
    }

    #[test]
    fn solve_joint_center_recovers_ball_pivot() {
        let pivot = [4.0f32, -2.5, 18.0];
        let mut ra: Vec<Transform3> = Vec::new();
        let mut rb: Vec<Transform3> = Vec::new();
        for f in 0..10 {
            let r_a = rot_z(f as f32 * 8.0);
            let r_b = rot_y(f as f32 * 11.0);
            let world_p = [f as f32 * 0.5, 1.0, 3.0];
            let rp_a = mat3_mul_vec(&r_a, pivot);
            let rp_b = mat3_mul_vec(&r_b, pivot);
            let t_a = [
                world_p[0] - rp_a[0],
                world_p[1] - rp_a[1],
                world_p[2] - rp_a[2],
            ];
            let t_b = [
                world_p[0] - rp_b[0],
                world_p[1] - rp_b[1],
                world_p[2] - rp_b[2],
            ];
            ra.push((r_a, t_a));
            rb.push((r_b, t_b));
        }
        let solved = solve_joint_center(&ra, &rb);
        for k in 0..3 {
            assert!(
                (solved[k] - pivot[k]).abs() < 1e-3,
                "pivot[{k}] = {} != {}",
                solved[k],
                pivot[k]
            );
        }
    }

    /// Build a synthetic 3-bone articulated mesh (root -> mid -> tip) plus a
    /// non-rigid squish frame (`frame 5`) to verify all 3 presets.
    fn synthetic_3bone_mesh_and_ref() -> (IrSkeletalMesh, IrCharacter) {
        let mut skel = IrSkeleton::new();
        skel.add_bone(IrBone::new("Root", -1));
        let mut b1 = IrBone::new("Spine", 0);
        b1.bind_translation = [0.0, 0.0, 20.0];
        skel.add_bone(b1);
        let mut b2 = IrBone::new("Head", 1);
        b2.bind_translation = [0.0, 0.0, 20.0];
        skel.add_bone(b2);

        // Build clean boxes of vertices around each bone.
        let mut ref_mesh = IrSkeletalMesh::new("SynthRef");
        ref_mesh.skeleton = skel.clone();
        let mut add_box = |z_base: f32, bone: u32, u_off: f32| {
            let offsets = [
                [-4.0, -4.0, 0.0],
                [4.0, -4.0, 0.0],
                [4.0, 4.0, 0.0],
                [-4.0, 4.0, 0.0],
                [-4.0, -4.0, 14.0],
                [4.0, -4.0, 14.0],
                [4.0, 4.0, 14.0],
                [-4.0, 4.0, 14.0],
            ];
            let base = ref_mesh.vertices.len() as u32;
            for (i, o) in offsets.iter().enumerate() {
                let mut v = IrVertex::new(
                    [o[0], o[1], z_base + o[2]],
                    [u_off + (i % 4) as f32 * 0.06, (i / 4) as f32 * 0.1 + 0.1],
                );
                v.influences.push(IrInfluence { bone, weight: 1.0 });
                ref_mesh.add_vertex(v);
            }
            let tris = [
                [0, 1, 2],
                [0, 2, 3],
                [4, 6, 5],
                [4, 7, 6],
                [0, 4, 5],
                [0, 5, 1],
                [1, 5, 6],
                [1, 6, 2],
                [2, 6, 7],
                [2, 7, 3],
                [3, 7, 4],
                [3, 4, 0],
            ];
            for t in tris {
                ref_mesh
                    .indices
                    .extend_from_slice(&[base + t[0], base + t[1], base + t[2]]);
            }
        };
        add_box(0.0, 0, 0.05);
        add_box(20.0, 1, 0.35);
        add_box(40.0, 2, 0.65);
        ref_mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: ref_mesh.indices.len() as u32,
        });
        ref_mesh.materials.push(IrMeshMaterial::default());

        let mut ref_char = IrCharacter::new("SynthRef");
        ref_char.skeleton = skel.clone();
        ref_char.mesh = ref_mesh.clone();
        ref_char.sync_mesh_skeleton();

        // Now generate 6 articulated animation frames (with frame 5 squishing Head non-rigidly!).
        let angles = [
            (0.0f32, 0.0f32, false), // upright canonical frame 0
            (15.0, 10.0, false),
            (25.0, 20.0, false),
            (-15.0, -10.0, false),
            (-20.0, -15.0, false),
            (0.0, 0.0, true), // non-rigid squish frame!
        ];

        let mut anim_frames: Vec<Vec<[f32; 3]>> = Vec::with_capacity(angles.len());
        let mut weapon_tris = Vec::with_capacity(angles.len());
        for &(a1, a2, squish) in &angles {
            let r0 = MAT3_IDENTITY;
            let t0 = [0.0f32, 0.0, 0.0];
            let r1 = rot_y(a1);
            let t1 = [0.0f32, 0.0, 20.0];
            let r2 = super::procrustes::mat3_mul(&r1, &rot_y(a2));
            let off2 = mat3_mul_vec(&r1, [0.0, 0.0, 20.0]);
            let t2 = [t1[0] + off2[0], t1[1] + off2[1], t1[2] + off2[2]];
            let frame_xfs = [(r0, t0), (r1, t1), (r2, t2)];
            let bind_pts = [[0.0f32, 0.0, 0.0], [0.0, 0.0, 20.0], [0.0, 0.0, 40.0]];

            let mut pts = Vec::with_capacity(ref_mesh.vertices.len());
            for v in &ref_mesh.vertices {
                let b = v.influences[0].bone as usize;
                let rel = [
                    v.position[0] - bind_pts[b][0],
                    v.position[1] - bind_pts[b][1],
                    v.position[2] - bind_pts[b][2],
                ];
                let mut rp = mat3_mul_vec(&frame_xfs[b].0, rel);
                if squish && b == 2 && v.position[2] > 48.0 {
                    // Non-rigid cartoon squash-and-stretch (radial expand + vertical compress).
                    rp[0] *= 1.6;
                    rp[1] *= 1.6;
                    rp[2] -= 5.0;
                }
                pts.push([
                    rp[0] + frame_xfs[b].1[0],
                    rp[1] + frame_xfs[b].1[1],
                    rp[2] + frame_xfs[b].1[2],
                ]);
            }
            anim_frames.push(pts);
            let wp = frame_xfs[1].1;
            let fwd = mat3_mul_vec(&frame_xfs[1].0, [10.0, 0.0, 0.0]);
            let dn = mat3_mul_vec(&frame_xfs[1].0, [0.0, 0.0, -5.0]);
            weapon_tris.push([
                wp,
                [wp[0] + fwd[0], wp[1] + fwd[1], wp[2] + fwd[2]],
                [wp[0] + dn[0], wp[1] + dn[1], wp[2] + dn[2]],
            ]);
        }

        let mut vm = IrSkeletalMesh::new("SynthVertex");
        vm.skeleton.add_bone(IrBone::new("root", -1));
        for (i, v) in ref_mesh.vertices.iter().enumerate() {
            let mut nv = IrVertex::new(anim_frames[0][i], v.uv);
            nv.influences.push(IrInfluence {
                bone: 0,
                weight: 1.0,
            });
            vm.add_vertex(nv);
        }
        vm.indices = ref_mesh.indices.clone();
        vm.sections = ref_mesh.sections.clone();
        vm.materials = ref_mesh.materials.clone();
        vm.weapon_triangle_frames = weapon_tris;
        for f in 1..anim_frames.len() {
            let deltas = anim_frames[f]
                .iter()
                .zip(&anim_frames[0])
                .map(|(p, p0)| [p[0] - p0[0], p[1] - p0[1], p[2] - p0[2]])
                .collect();
            vm.morph_targets.push(IrMorphTarget {
                name: format!("frame_{f}"),
                position_deltas: deltas,
            });
        }
        vm.morph_sequences.push(IrMorphSequence {
            name: "WalkSquish".into(),
            start_frame: 0,
            num_frames: anim_frames.len() as u32,
            rate: 15.0,
        });

        (vm, ref_char)
    }

    fn static_tetrahedron() -> (IrSkeletalMesh, IrCharacter) {
        let mut reference = IrCharacter::new("Tetrahedron");
        reference.skeleton.add_bone(IrBone::new("Root", -1));
        reference.skeleton.add_bone(IrBone::new("Body", 0));
        reference.sync_mesh_skeleton();
        for p in [
            [0.0, -1.0, 0.0],
            [0.0, 10.0, 0.0],
            [3.0, 10.0, 0.0],
            [0.0, 10.0, 4.0],
        ] {
            let mut v = IrVertex::new(p, [0.0; 2]);
            v.influences.push(IrInfluence {
                bone: 0,
                weight: 1.0,
            });
            reference.mesh.add_vertex(v);
        }
        reference.mesh.indices = vec![0, 1, 2, 0, 3, 1, 0, 2, 3, 1, 3, 2];
        let mut mesh = reference.mesh.clone();
        mesh.morph_targets.push(IrMorphTarget {
            name: "frame_1".into(),
            position_deltas: vec![[0.0; 3]; 4],
        });
        (mesh, reference)
    }

    #[test]
    fn blank_reference_uvs_preserve_edges() {
        let (mesh, reference) = static_tetrahedron();
        let opts = VertexToSkeletalOptions {
            reference_rig: Some(reference),
            ..Default::default()
        };
        let (baked, report) = bake_with_reference_rig(&mesh, &opts).unwrap();
        assert!(!report.oracle_metrics.unwrap().shared_uv_atlas);
        for (i, j) in weld::WeldedMesh::from_mesh(&mesh).unwrap().edges {
            let length =
                |m: &IrSkeletalMesh| weld::dist3(m.vertices[i].position, m.vertices[j].position);
            assert!((length(&baked.mesh) - length(&mesh)).abs() < 1e-3);
        }
    }

    #[test]
    fn reference_rotation_is_independent_of_vertex_order() {
        let (mesh, mut reference) = static_tetrahedron();
        let welded = weld::WeldedMesh::from_mesh(&mesh).unwrap();
        let rig = &mut reference.mesh;
        rig.skeleton.bones[1].bind_rotation = procrustes::mat3_to_quat(&rot_z(90.0));
        rig.skeleton.add_bone(IrBone::new("Tip", 1));
        rig.skeleton.bones[2].bind_translation = [10.0, 0.0, 0.0];
        for v in &mut rig.vertices {
            v.influences[0].bone = 2;
        }
        for _ in 0..2 {
            let fit = ref_fit::fit_with_reference_rig(&welded, rig, &Default::default()).unwrap();
            let (r, _) = fit.bind_globals[1];
            assert!((r[1][0] - 1.0).abs() < 1e-5);
            assert!(weld::dist3(fit.bind_globals[2].1, [0.0, 10.0, 0.0]) < 1e-4);
            rig.vertices.swap(0, 1);
        }
    }

    #[test]
    fn degenerate_weapon_triangle_keeps_origin_and_last_rotation() {
        let (mut mesh, _) = static_tetrahedron();
        let flat = [[51.0, 0.0, 0.0], [52.0, 0.0, 0.0], [53.0, 0.0, 0.0]];
        let turned = [[10.0, 0.0, 0.0], [10.0, 1.0, 0.0], [10.0, 0.0, -1.0]];
        let straight = [[1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [1.0, 0.0, -1.0]];
        mesh.weapon_triangle_frames = vec![flat, turned, flat, straight];
        mesh.morph_targets.resize(3, mesh.morph_targets[0].clone());
        let (baked, _) = bake_vertex_to_skeletal(&mesh, &Default::default()).unwrap();
        let weapon = baked.skeleton.bone_index("Bone_weapon").unwrap();
        for (f, tri) in mesh.weapon_triangle_frames.iter().enumerate() {
            let locals: Vec<_> = baked.animations[0]
                .tracks
                .iter()
                .map(|t| (t.rotations[f], t.translations[f]))
                .collect();
            let (r, t) = eval_fk(&baked.skeleton, Some(&locals))[weapon];
            assert!(weld::dist3(t, tri[0]) < 1e-4, "frame {f}: {t:?}");
            let forward = if f == 1 || f == 2 {
                [0.0, 1.0, 0.0]
            } else {
                [1.0, 0.0, 0.0]
            };
            assert!(weld::dist3(mat3_mul_vec(&r, [1.0, 0.0, 0.0]), forward) < 1e-4);
        }
    }

    #[test]
    fn rejects_non_finite_reference_data() {
        let (mesh, reference) = static_tetrahedron();
        for invalid in [f32::NAN, f32::INFINITY] {
            for component in 0..10 {
                let mut rig = reference.clone();
                let bone = &mut rig.mesh.skeleton.bones[0];
                match component {
                    0..=2 => bone.bind_translation[component] = invalid,
                    3..=6 => bone.bind_rotation[component - 3] = invalid,
                    _ => rig.mesh.vertices[0].position[component - 7] = invalid,
                }
                let opts = VertexToSkeletalOptions {
                    reference_rig: Some(rig),
                    ..Default::default()
                };
                let err = bake_with_reference_rig(&mesh, &opts).unwrap_err();
                assert!(matches!(err, ParseError::InvalidData { .. }), "{err:?}");
            }
        }
    }

    #[test]
    fn unskinned_attachments_follow_virtual_root() {
        let (mut mesh, mut reference) = static_tetrahedron();
        mesh.morph_targets[0].position_deltas.fill([10.0, 0.0, 0.0]);
        for v in &mut reference.mesh.vertices {
            v.influences[0].bone = 1;
        }
        let skel = &mut reference.mesh.skeleton;
        skel.add_bone(IrBone::new("Mount", 0));
        skel.add_bone(IrBone::new("Bone_weapon", 2));
        skel.bones[2].bind_translation = [1.0, 2.0, 3.0];
        skel.bones[3].bind_translation = [4.0, 0.0, 0.0];
        let welded = weld::WeldedMesh::from_mesh(&mesh).unwrap();
        let mut opts = VertexToSkeletalOptions::for_preset(SkeletalBakePreset::HighFidelity);
        opts.max_bones = Some(4);
        let mut rig = ref_fit::fit_with_reference_rig(&welded, &reference.mesh, &opts).unwrap();
        ssdr::optimize_ssdr(&welded, &mut rig, &opts);
        let t = rig.bone_poses[3][1].1;
        assert!(weld::dist3(t, [15.0, 2.0, 3.0]) < 1e-4, "{t:?}");
    }

    #[test]
    fn overlapping_sequences_score_each_frame_once() {
        let (mut mesh, _) = static_tetrahedron();
        mesh.morph_sequences.push(IrMorphSequence {
            name: "All".into(),
            start_frame: 0,
            num_frames: 2,
            rate: 30.0,
        });
        let opts = VertexToSkeletalOptions::default();
        let welded = weld::WeldedMesh::from_mesh(&mesh).unwrap();
        let mut rig = auto_rig::fit_automatic(&welded, &opts).unwrap();
        rig.bone_poses[0][1].1[0] += 2.0;
        let mut score = |mesh: &IrSkeletalMesh| {
            let baked = tracks::build_character(mesh, &welded, &mut rig, &opts);
            let r = metrics::evaluate_bake_report(mesh, &welded, &baked, &rig, 0);
            (r.mean_error_uu, r.p95_error_uu, r.max_error_uu)
        };
        let baseline = score(&mesh);
        assert_eq!(baseline, (1.0, 2.0, 2.0));
        mesh.morph_sequences.push(IrMorphSequence {
            name: "Idle".into(),
            start_frame: 0,
            num_frames: 1,
            rate: 30.0,
        });
        assert_eq!(score(&mesh), baseline);
    }

    #[test]
    fn sided_suffixes_detect_mixed_hand_weights() {
        let (mesh, reference) = static_tetrahedron();
        let mut baked = reference.clone();
        for name in ["hand_l", "hand_r", "upperarm_L", "upperarm_R"] {
            baked.skeleton.add_bone(IrBone::new(name, 0));
        }
        baked.sync_mesh_skeleton();
        baked.mesh.vertices[0].influences = [2, 3]
            .map(|bone| IrInfluence { bone, weight: 0.5 })
            .to_vec();
        let oracle = evaluate_against_oracle(&mesh, &baked, &reference).unwrap();
        assert_eq!(oracle.cross_limb_violations, 1);
        assert_eq!(
            ref_fit::classify_bone_sides(&baked.skeleton),
            [0, 0, -1, 1, -1, 1]
        );
    }

    #[test]
    fn equal_raw_weights_prefer_lower_bone_index() {
        let (mesh, mut reference) = synthetic_3bone_mesh_and_ref();
        let welded = weld::WeldedMesh::from_mesh(&mesh).unwrap();
        reference.mesh.indices.clear();
        reference.mesh.vertices[0].position[0] += 0.5;
        let [first, reversed] = [[0, 1], [1, 0]].map(|pair| {
            for v in &mut reference.mesh.vertices {
                v.influences = pair.map(|bone| IrInfluence { bone, weight: 0.5 }).to_vec();
            }
            let transfer =
                ref_fit::transfer_oracle_correspondence(&welded, &reference.mesh, 4, false)
                    .unwrap();
            assert_eq!(transfer.weld_target_raw_bone, vec![0; welded.vert_count()]);
            ref_fit::fit_with_reference_rig(&welded, &reference.mesh, &Default::default())
                .unwrap()
                .bind_positions
        });
        assert_eq!(first, reversed);
    }

    #[test]
    fn character_bakes_keep_source_units_and_placement() {
        let (mesh, reference) = static_tetrahedron();
        let mut source = reference.clone();
        source.mesh = mesh;
        source.mesh.meters_per_uu = crate::ir::METERS_PER_UU_UE1_UE2;
        source.mesh.legacy_placement = Some(crate::ir::mesh::LegacyMeshPlacement {
            origin: [1.0, 2.0, 3.0],
            rotation: [0, 0, 16384],
            scale: [0.5; 3],
        });
        let mut opts = VertexToSkeletalOptions::default();
        let (auto, _) = bake_character_vertex_to_skeletal(&source, &opts).unwrap();
        opts.reference_rig = Some(reference);
        let (fitted, _) = bake_character_with_reference_rig(&source, &opts).unwrap();
        for baked in [auto, fitted] {
            assert_eq!(baked.mesh.meters_per_uu, source.mesh.meters_per_uu);
            assert_eq!(baked.mesh.legacy_placement, source.mesh.legacy_placement);
        }
    }

    #[test]
    fn weight_inpainting_bakes_synthetic_reference_without_flips() {
        let (vm, ref_char) = synthetic_3bone_mesh_and_ref();
        let mut base = VertexToSkeletalOptions::for_preset(SkeletalBakePreset::GameReady);
        base.reference_rig = Some(ref_char);
        let (_, plain) = bake_with_reference_rig(&vm, &base).unwrap();
        let mut opts = base.clone();
        opts.weight_inpainting = true;
        let (baked, report) = bake_with_reference_rig(&vm, &opts).unwrap();
        assert_eq!(report.flip_count, 0);
        assert!(baked.skeleton.bone_index("Bone_weapon").is_some());
        for v in &baked.mesh.vertices {
            let sum: f32 = v.influences.iter().map(|i| i.weight).sum();
            assert!((sum - 1.0).abs() < 1e-3, "weights sum to {sum}");
        }
        // The synthetic mesh matches its reference closely, so inpainting
        // must not make the fit worse.
        assert!(
            report.max_error_uu <= plain.max_error_uu + 1e-3,
            "inpainted {} vs plain {}",
            report.max_error_uu,
            plain.max_error_uu
        );
    }

    #[test]
    fn synthetic_3bone_all_presets_preserve_articulation_and_lossless_squish() {
        let (vm, ref_char) = synthetic_3bone_mesh_and_ref();

        for preset in [
            SkeletalBakePreset::GameReady,
            SkeletalBakePreset::HighFidelity,
            SkeletalBakePreset::Lossless,
        ] {
            let mut opts = VertexToSkeletalOptions::for_preset(preset);
            opts.reference_rig = Some(ref_char.clone());
            let (baked, report) = bake_with_reference_rig(&vm, &opts).unwrap();
            assert_eq!(report.flip_count, 0, "{preset:?} had flips");
            assert!(
                baked.skeleton.bone_index("Bone_weapon").is_some(),
                "{preset:?} missing Bone_weapon"
            );
            assert_eq!(baked.animations.len(), 1);
            assert_eq!(baked.animations[0].name, "WalkSquish");
            assert_eq!(baked.skeleton, baked.mesh.skeleton);

            // Check the Standard local spine rotation and Bone_weapon tracking on frame 2.
            let locals_f2: Vec<_> = (0..baked.skeleton.bones.len())
                .map(|b| {
                    let tr = &baked.animations[0].tracks[b];
                    (tr.rotations[2], tr.translations[2])
                })
                .collect();
            let g_f2 = eval_fk(&baked.skeleton, Some(&locals_f2));
            let wb = baked.skeleton.bone_index("Bone_weapon").unwrap();
            let wp = g_f2[wb].1;
            assert!(
                (wp[0].powi(2) + wp[1].powi(2) + (wp[2] - 20.0).powi(2)).sqrt() < 0.05,
                "Bone_weapon translation mismatch on frame 2: {wp:?}"
            );
            // A +25 degree Y turn has positive y*w for either quaternion sign.
            let q_spine = locals_f2[1].0;
            assert!(
                q_spine[1] * q_spine[3] > 0.15,
                "preset={preset:?} mean={:.3} g0={:?} g1={:?} g2={:?} q_spine={q_spine:?}",
                report.mean_error_uu,
                g_f2[0].0,
                g_f2[1].0,
                g_f2[2].0,
            );

            let oracle = report.oracle_metrics.as_ref().unwrap();
            assert!(oracle.shared_uv_atlas);
            assert_eq!(oracle.cross_limb_violations, 0);

            match preset {
                SkeletalBakePreset::GameReady => {
                    assert_eq!(report.residual_morph_count, 0);
                    // Non-rigid frame 5 creates ~5 UU max on squished verts, rigid frames < 0.05 UU.
                    let g = eval_fk(&baked.skeleton, None);
                    assert_eq!(g.len(), baked.skeleton.bones.len());
                    assert!(report.mean_error_uu < 0.5, "{report:?}");
                }
                SkeletalBakePreset::HighFidelity => {
                    assert_eq!(report.residual_morph_count, 0);
                    assert!(report.mean_error_uu < 0.35, "{report:?}");
                }
                SkeletalBakePreset::Lossless => {
                    assert!(report.residual_morph_count >= 1);
                    assert!(
                        report.max_error_uu <= opts.residual_threshold_uu + 1e-4,
                        "{report:?}"
                    );
                }
            }
        }
    }

    #[test]
    #[ignore]
    fn bench_ut99_ps2_reference_pairs() {
        use crate::assets::{psk, ue1};
        use crate::package::Package;
        use std::path::PathBuf;

        let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
        let ut99_sys = std::env::var_os("UNREALIZER_UT99_SYS")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                home.join(".local/share/Steam/steamapps/common/Unreal Tournament/System")
            });
        let ps2_dir = std::env::var_os("UNREALIZER_UT99_PS2_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                home.join("Projects/UT99 Characters for UT2004/work/01_extract/ps2_skeletal/src")
            });

        let pairs = [
            ("Soldier", "BotPack.u", "ut_ps2_male.PSK"),
            ("SGirl", "BotPack.u", "ut_ps2_fem_soldier.PSK"),
            ("Commando", "BotPack.u", "ut_ps2_male_commando.PSK"),
            ("FCommando", "BotPack.u", "ut_ps2_fem_commando.PSK"),
            ("TSkM", "epiccustommodels.u", "ut_ps2_male_skaarj.PSK"),
        ];

        println!(
            "\n{:<10} {:<12} {:>5} {:>4} {:>5} {:>8} {:>8} {:>8} {:>7} {:>7} {:>6} {:>6} {:>7} {:>5} {:>5}",
            "Char",
            "Preset",
            "Bones",
            "Aux",
            "Morph",
            "MeanUU",
            "P95UU",
            "MaxUU",
            "Mean%H",
            "Stretch",
            "Jnt%H",
            "MedUV",
            "WtL1",
            "XLimb",
            "Flips"
        );
        println!("{}", "-".repeat(120));

        for (asset_name, pkg_name, psk_name) in pairs {
            let pkg_bytes = std::fs::read(ut99_sys.join(pkg_name)).expect("read UE1 pkg");
            let pkg = Package::parse(&pkg_bytes).expect("parse UE1 pkg");
            let export = ue1::find_vertex_mesh(&pkg, Some(asset_name)).expect("find vertex mesh");
            let pc_mesh =
                ue1::read_vertex_mesh_export(&pkg, export, &pkg_bytes).expect("read vertex mesh");

            let psk_bytes = std::fs::read(ps2_dir.join(psk_name)).expect("read PSK");
            let psk_stem = psk_name.trim_end_matches(".PSK");
            let ps2_mesh = psk::read_psk(psk_stem, &psk_bytes).expect("parse PSK");
            let mut ref_char = IrCharacter::new(psk_stem);
            ref_char.skeleton = ps2_mesh.skeleton.clone();
            ref_char.mesh = ps2_mesh;
            ref_char.sync_mesh_skeleton();

            // `UNREALIZER_BENCH_INPAINT=1` also runs each preset with weight
            // inpainting (rows marked `+inp`) to compare against plain transfer.
            let inpaint_modes: &[bool] = if std::env::var_os("UNREALIZER_BENCH_INPAINT").is_some() {
                &[false, true]
            } else {
                &[false]
            };
            for (preset, inpaint) in [
                SkeletalBakePreset::GameReady,
                SkeletalBakePreset::HighFidelity,
                SkeletalBakePreset::Lossless,
            ]
            .into_iter()
            .flat_map(|p| inpaint_modes.iter().map(move |&i| (p, i)))
            {
                let mut opts = VertexToSkeletalOptions::for_preset(preset);
                opts.reference_rig = Some(ref_char.clone());
                opts.weight_inpainting = inpaint;
                let (baked, r) = bake_with_reference_rig(&pc_mesh, &opts).expect("bake");
                let o = r.oracle_metrics.as_ref().unwrap();
                println!(
                    "{:<10} {:<12} {:>5} {:>4} {:>5} {:>8.3} {:>8.3} {:>8.3} {:>6.3}% {:>7.3} {:>5.2}% {:>6.4} {:>7.3} {:>5} {:>5}  (worst={}[{}])",
                    asset_name,
                    format!("{preset:?}{}", if inpaint { "+inp" } else { "" }),
                    r.bone_count,
                    r.aux_bone_count,
                    r.residual_morph_count,
                    r.mean_error_uu,
                    r.p95_error_uu,
                    r.max_error_uu,
                    r.mean_error_pct_height,
                    r.max_edge_stretch,
                    o.mean_joint_error_pct_height,
                    o.median_uv_distance,
                    o.skin_weight_l1_error,
                    o.cross_limb_violations,
                    r.flip_count,
                    r.worst_sequence,
                    r.worst_frame,
                );
                let _ = baked;
            }
        }
    }

    /// Score Unrealizer's own SSDR solver against EA's dem-bones on official
    /// UT99 vertex meshes. dem-bones gets the same bone count but no bone
    /// hierarchy or rigid-length limits, so its error is a lower bound for
    /// plain linear blend skinning, not a target a game rig must reach.
    /// See docs/dem-bones-reference.md. Needs `DEM_BONES_DRIVER` (from
    /// `scripts/dem-bones/run.sh`) and `UNREALIZER_UT99_SYS`.
    #[test]
    #[ignore]
    fn bench_dem_bones_reference() {
        use crate::assets::ue1;
        use crate::package::Package;
        use std::fmt::Write as _;
        use std::path::PathBuf;

        let Some(driver) = std::env::var_os("DEM_BONES_DRIVER").map(PathBuf::from) else {
            eprintln!("set DEM_BONES_DRIVER (scripts/dem-bones/run.sh prints it)");
            return;
        };
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
        let ut99_sys = std::env::var_os("UNREALIZER_UT99_SYS")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                home.join(".local/share/Steam/steamapps/common/Unreal Tournament/System")
            });
        let iters: usize = std::env::var("DEM_BONES_ITERS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(30);
        let chars = [
            ("Soldier", "BotPack.u"),
            ("SGirl", "BotPack.u"),
            ("Commando", "BotPack.u"),
            ("FCommando", "BotPack.u"),
            ("TSkM", "epiccustommodels.u"),
        ];
        println!(
            "\n{:<10} {:<14} {:>5} {:>8} {:>8} {:>8}",
            "Char", "Solver", "Bones", "MeanUU", "P95UU", "MaxUU"
        );
        for (asset_name, pkg_name) in chars {
            let Ok(pkg_bytes) = std::fs::read(ut99_sys.join(pkg_name)) else {
                println!("{asset_name}: {pkg_name} not found");
                continue;
            };
            let pkg = Package::parse(&pkg_bytes).expect("parse UE1 pkg");
            let export = ue1::find_vertex_mesh(&pkg, Some(asset_name)).expect("find vertex mesh");
            let mesh =
                ue1::read_vertex_mesh_export(&pkg, export, &pkg_bytes).expect("read vertex mesh");
            let welded = weld::WeldedMesh::from_mesh(&mesh).expect("weld");

            let mut bone_counts = Vec::new();
            for preset in [
                SkeletalBakePreset::GameReady,
                SkeletalBakePreset::HighFidelity,
            ] {
                let opts = VertexToSkeletalOptions::for_preset(preset);
                let (_, r) = bake_vertex_to_skeletal(&mesh, &opts).expect("bake");
                bone_counts.push(r.bone_count);
                println!(
                    "{:<10} {:<14} {:>5} {:>8.3} {:>8.3} {:>8.3}",
                    asset_name,
                    format!("{preset:?}"),
                    r.bone_count,
                    r.mean_error_uu,
                    r.p95_error_uu,
                    r.max_error_uu
                );
            }

            for bones in bone_counts {
                let mut dump = String::new();
                let nv = welded.vert_count();
                let nf = welded.frame_count();
                let _ = writeln!(dump, "uzdb 1\n{nv} {nf} {bones} 4 {iters}");
                for p in &welded.frames[0] {
                    let _ = writeln!(dump, "{} {} {}", p[0], p[1], p[2]);
                }
                for frame in &welded.frames {
                    for p in frame {
                        let _ = writeln!(dump, "{} {} {}", p[0], p[1], p[2]);
                    }
                }
                let _ = writeln!(dump, "{}", welded.triangles.len());
                for t in &welded.triangles {
                    let _ = writeln!(dump, "{} {} {}", t[0], t[1], t[2]);
                }
                let path = std::env::temp_dir().join(format!("uzdb-{asset_name}.txt"));
                std::fs::write(&path, dump).expect("write dump");
                let out = std::process::Command::new(&driver)
                    .arg(&path)
                    .output()
                    .expect("run dem-bones driver");
                let _ = std::fs::remove_file(&path);
                let text = String::from_utf8_lossy(&out.stdout);
                let get = |k: &str| {
                    text.lines()
                        .find_map(|l| l.strip_prefix(k)?.trim().parse::<f64>().ok())
                        .unwrap_or(f64::NAN)
                };
                println!(
                    "{:<10} {:<14} {:>5} {:>8.3} {:>8.3} {:>8.3}",
                    asset_name,
                    "dem-bones",
                    get("bones ") as usize,
                    get("mean "),
                    get("p95 "),
                    get("max ")
                );
            }
        }
    }

    /// Build a synthetic upright bilateral biped vertex mesh with articulated
    /// arms, legs, torso, head, weapon triangle, and a non-rigid squish frame.
    fn synthetic_biped_mesh() -> IrSkeletalMesh {
        struct PartSpec {
            lo: [f32; 3],
            hi: [f32; 3],
            pivot: [f32; 3],
            kind: u8, // 0=pelvis,1=torso,2=head,3=larm,4=lfore,5=rarm,6=rfore,7=lleg,8=lcalf,9=rleg,10=rcalf
        }
        let parts = [
            PartSpec {
                lo: [-5.0, -7.0, 48.0],
                hi: [5.0, 7.0, 60.0],
                pivot: [0.0, 0.0, 52.0],
                kind: 0,
            },
            PartSpec {
                lo: [-5.0, -8.0, 60.0],
                hi: [5.0, 8.0, 77.0],
                pivot: [0.0, 0.0, 60.0],
                kind: 1,
            },
            PartSpec {
                lo: [-4.0, -4.0, 78.0],
                hi: [4.0, 4.0, 90.0],
                pivot: [0.0, 0.0, 78.0],
                kind: 2,
            },
            PartSpec {
                lo: [-3.0, -14.0, 64.0],
                hi: [3.0, -9.0, 76.0],
                pivot: [0.0, -10.5, 74.0],
                kind: 3,
            },
            PartSpec {
                lo: [-2.5, -17.0, 46.0],
                hi: [2.5, -11.0, 64.0],
                pivot: [0.0, -13.0, 64.0],
                kind: 4,
            },
            PartSpec {
                lo: [-3.0, 9.0, 64.0],
                hi: [3.0, 14.0, 76.0],
                pivot: [0.0, 10.5, 74.0],
                kind: 5,
            },
            PartSpec {
                lo: [-2.5, 11.0, 46.0],
                hi: [2.5, 17.0, 64.0],
                pivot: [0.0, 13.0, 64.0],
                kind: 6,
            },
            PartSpec {
                lo: [-4.0, -8.5, 28.0],
                hi: [4.0, -3.5, 48.0],
                pivot: [0.0, -6.0, 48.0],
                kind: 7,
            },
            PartSpec {
                lo: [-3.0, -10.0, 5.0],
                hi: [3.0, -5.0, 28.0],
                pivot: [0.0, -7.5, 28.0],
                kind: 8,
            },
            PartSpec {
                lo: [-3.0, -10.0, 0.0],
                hi: [7.0, -5.0, 5.0],
                pivot: [0.0, -7.5, 5.0],
                kind: 8,
            },
            PartSpec {
                lo: [-4.0, 3.5, 28.0],
                hi: [4.0, 8.5, 48.0],
                pivot: [0.0, 6.0, 48.0],
                kind: 9,
            },
            PartSpec {
                lo: [-3.0, 5.0, 5.0],
                hi: [3.0, 10.0, 28.0],
                pivot: [0.0, 7.5, 28.0],
                kind: 10,
            },
            PartSpec {
                lo: [-3.0, 5.0, 0.0],
                hi: [7.0, 10.0, 5.0],
                pivot: [0.0, 7.5, 5.0],
                kind: 10,
            },
        ];

        let mut base_pts: Vec<([f32; 3], usize)> = Vec::new();
        let mut indices: Vec<u32> = Vec::new();
        let box_tris = [
            [0, 1, 2],
            [0, 2, 3],
            [4, 6, 5],
            [4, 7, 6],
            [0, 4, 5],
            [0, 5, 1],
            [1, 5, 6],
            [1, 6, 2],
            [2, 6, 7],
            [2, 7, 3],
            [3, 7, 4],
            [3, 4, 0],
        ];
        for (pi, part) in parts.iter().enumerate() {
            let base = base_pts.len() as u32;
            let [x0, y0, z0] = part.lo;
            let [x1, y1, z1] = part.hi;
            let corners = [
                [x0, y0, z0],
                [x1, y0, z0],
                [x1, y1, z0],
                [x0, y1, z0],
                [x0, y0, z1],
                [x1, y0, z1],
                [x1, y1, z1],
                [x0, y1, z1],
            ];
            for p in corners {
                base_pts.push((p, pi));
            }
            for t in box_tris {
                indices.extend_from_slice(&[base + t[0], base + t[1], base + t[2]]);
            }
        }

        let poses = [
            (0.0f32, 0.0f32, 0.0f32, false),
            (18.0, 22.0, -15.0, false),
            (-18.0, -15.0, 20.0, false),
            (10.0, 30.0, 10.0, false),
            (-12.0, -25.0, -18.0, false),
            (0.0, 0.0, 0.0, true), // non-rigid head squash frame
        ];

        let mut anim_frames: Vec<Vec<[f32; 3]>> = Vec::with_capacity(poses.len());
        let mut weapon_tris = Vec::with_capacity(poses.len());
        for &(arm_deg, knee_deg, head_deg, squish) in &poses {
            let r_spine = rot_y(arm_deg * 0.35);
            let r_head = rot_y(head_deg);
            let r_larm = rot_y(-arm_deg);
            let r_rarm = rot_y(arm_deg);
            let r_lfore = rot_y(-arm_deg * 1.8);
            let r_rfore = rot_y(arm_deg * 1.8);
            let r_lleg = rot_y(knee_deg * 0.4);
            let r_lcalf = rot_y(knee_deg);
            let r_rleg = rot_y(-knee_deg * 0.4);
            let r_rcalf = rot_y(-knee_deg);

            let rot_around = |p: [f32; 3], piv: [f32; 3], r: &[[f32; 3]; 3]| -> [f32; 3] {
                let rel = [p[0] - piv[0], p[1] - piv[1], p[2] - piv[2]];
                let rp = mat3_mul_vec(r, rel);
                [rp[0] + piv[0], rp[1] + piv[1], rp[2] + piv[2]]
            };

            let mut frame = Vec::with_capacity(base_pts.len());
            for &(p, pi) in &base_pts {
                let pt = match parts[pi].kind {
                    0 => p,
                    1 => rot_around(p, parts[pi].pivot, &r_spine),
                    2 => {
                        let mut q = rot_around(p, parts[pi].pivot, &r_head);
                        if squish && p[2] > 85.0 {
                            q[0] *= 1.5;
                            q[1] *= 1.5;
                            q[2] -= 4.0;
                        }
                        q
                    }
                    3 => rot_around(p, parts[3].pivot, &r_larm),
                    4 => rot_around(
                        rot_around(p, parts[4].pivot, &r_lfore),
                        parts[3].pivot,
                        &r_larm,
                    ),
                    5 => rot_around(p, parts[5].pivot, &r_rarm),
                    6 => rot_around(
                        rot_around(p, parts[6].pivot, &r_rfore),
                        parts[5].pivot,
                        &r_rarm,
                    ),
                    7 => rot_around(p, parts[7].pivot, &r_lleg),
                    8 => rot_around(
                        rot_around(p, parts[8].pivot, &r_lcalf),
                        parts[7].pivot,
                        &r_lleg,
                    ),
                    9 => rot_around(p, parts[9].pivot, &r_rleg),
                    _ => rot_around(
                        rot_around(p, parts[10].pivot, &r_rcalf),
                        parts[9].pivot,
                        &r_rleg,
                    ),
                };
                frame.push(pt);
            }
            anim_frames.push(frame);
            let r_hand = rot_around([0.0, 14.0, 48.0], parts[6].pivot, &r_rfore);
            let wp = rot_around(r_hand, parts[5].pivot, &r_rarm);
            let fwd = mat3_mul_vec(&r_rfore, [8.0, 0.0, 0.0]);
            let up = mat3_mul_vec(&r_rfore, [0.0, 0.0, 4.0]);
            weapon_tris.push([
                wp,
                [wp[0] + fwd[0], wp[1] + fwd[1], wp[2] + fwd[2]],
                [wp[0] - up[0], wp[1] - up[1], wp[2] - up[2]],
            ]);
        }

        let mut mesh = IrSkeletalMesh::new("SynthBiped");
        mesh.skeleton.add_bone(IrBone::new("root", -1));
        for &(p, _) in &base_pts {
            let mut v = IrVertex::new(p, [0.5, 0.5]);
            v.influences.push(IrInfluence {
                bone: 0,
                weight: 1.0,
            });
            mesh.add_vertex(v);
        }
        mesh.indices = indices;
        mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: mesh.indices.len() as u32,
        });
        mesh.materials.push(IrMeshMaterial::default());
        mesh.weapon_triangle_frames = weapon_tris;
        for f in 1..anim_frames.len() {
            let deltas = anim_frames[f]
                .iter()
                .zip(&anim_frames[0])
                .map(|(p, p0)| [p[0] - p0[0], p[1] - p0[1], p[2] - p0[2]])
                .collect();
            mesh.morph_targets.push(IrMorphTarget {
                name: format!("frame_{f}"),
                position_deltas: deltas,
            });
        }
        mesh.morph_sequences.push(IrMorphSequence {
            name: "IdleWalk".into(),
            start_frame: 0,
            num_frames: anim_frames.len() as u32,
            rate: 15.0,
        });
        mesh
    }

    #[test]
    fn blind_synthetic_3bone_general_all_presets() {
        let (vm, _) = synthetic_3bone_mesh_and_ref();
        let welded = weld::WeldedMesh::from_mesh(&vm).unwrap();
        let (arch, _) = auto_rig::detect_archetype(&welded);
        assert_eq!(arch, AutoArchetype::General);

        for preset in [
            SkeletalBakePreset::GameReady,
            SkeletalBakePreset::HighFidelity,
            SkeletalBakePreset::Lossless,
        ] {
            let opts = VertexToSkeletalOptions::for_preset(preset);
            let (baked, report) = bake_vertex_to_skeletal(&vm, &opts).unwrap();
            assert_eq!(report.flip_count, 0, "{preset:?} had flips");
            assert!(report.oracle_metrics.is_none());
            assert!(
                baked.skeleton.bone_index("Bone_weapon").is_some(),
                "{preset:?} missing Bone_weapon"
            );
            assert_eq!(baked.animations.len(), 1);
            assert_eq!(baked.animations[0].name, "WalkSquish");
            assert_eq!(baked.skeleton, baked.mesh.skeleton);

            match preset {
                SkeletalBakePreset::GameReady => {
                    assert_eq!(report.residual_morph_count, 0);
                    assert!(report.mean_error_uu < 0.75, "{report:?}");
                }
                SkeletalBakePreset::HighFidelity => {
                    assert_eq!(report.residual_morph_count, 0);
                    assert!(report.mean_error_uu < 0.35, "{report:?}");
                }
                SkeletalBakePreset::Lossless => {
                    assert!(report.residual_morph_count >= 1);
                    assert!(
                        report.max_error_uu <= opts.residual_threshold_uu + 1e-4,
                        "{report:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn blind_synthetic_biped_all_presets() {
        let vm = synthetic_biped_mesh();
        let welded = weld::WeldedMesh::from_mesh(&vm).unwrap();
        let (arch, _) = auto_rig::detect_archetype(&welded);
        assert_eq!(arch, AutoArchetype::Biped);

        for preset in [
            SkeletalBakePreset::GameReady,
            SkeletalBakePreset::HighFidelity,
            SkeletalBakePreset::Lossless,
        ] {
            let opts = VertexToSkeletalOptions::for_preset(preset);
            let (baked, report) = bake_vertex_to_skeletal(&vm, &opts).unwrap();
            assert_eq!(report.flip_count, 0, "{preset:?} had flips");
            assert!(
                baked.skeleton.bone_index("Bip01 Pelvis").is_some(),
                "{preset:?} missing Bip01 Pelvis"
            );
            assert!(
                baked.skeleton.bone_index("Bip01 Head").is_some(),
                "{preset:?} missing Bip01 Head"
            );
            assert!(
                baked.skeleton.bone_index("Bone_weapon").is_some(),
                "{preset:?} missing Bone_weapon"
            );
            assert_eq!(baked.animations.len(), 1);
            assert_eq!(baked.animations[0].name, "IdleWalk");

            match preset {
                SkeletalBakePreset::GameReady => {
                    assert_eq!(report.bone_count, 26);
                    assert_eq!(report.residual_morph_count, 0);
                    assert!(report.mean_error_uu < 1.0, "{report:?}");
                }
                SkeletalBakePreset::HighFidelity => {
                    assert_eq!(report.residual_morph_count, 0);
                    assert!(report.mean_error_uu < 0.35, "{report:?}");
                }
                SkeletalBakePreset::Lossless => {
                    assert!(report.residual_morph_count >= 1);
                    assert!(
                        report.max_error_uu <= opts.residual_threshold_uu + 1e-4,
                        "{report:?}"
                    );
                }
            }
        }
    }

    #[test]
    #[ignore]
    fn bench_ut99_blind_and_generalization() {
        use crate::assets::{psk, ue1};
        use crate::package::Package;
        use std::path::{Path, PathBuf};

        let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
        let ut99_sys = std::env::var_os("UNREALIZER_UT99_SYS")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                home.join(".local/share/Steam/steamapps/common/Unreal Tournament/System")
            });
        let ps2_dir = std::env::var_os("UNREALIZER_UT99_PS2_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                home.join("Projects/UT99 Characters for UT2004/work/01_extract/ps2_skeletal/src")
            });

        let resolve_pkg_ci = |dir: &Path, target: &str| -> Option<PathBuf> {
            let direct = dir.join(target);
            if direct.is_file() {
                return Some(direct);
            }
            let entries = std::fs::read_dir(dir).ok()?;
            for entry in entries.flatten() {
                let p = entry.path();
                if p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(target))
                {
                    return Some(p);
                }
            }
            None
        };

        let tier1 = [
            ("Soldier", "BotPack.u", Some("ut_ps2_male.PSK")),
            ("SGirl", "BotPack.u", Some("ut_ps2_fem_soldier.PSK")),
            ("Commando", "BotPack.u", Some("ut_ps2_male_commando.PSK")),
            ("FCommando", "BotPack.u", Some("ut_ps2_fem_commando.PSK")),
            ("TSkM", "epiccustommodels.u", Some("ut_ps2_male_skaarj.PSK")),
        ];
        let tier2 = [
            ("Boss", "BotPack.u", &["Boss"][..]),
            ("Male1", "UnrealI.u", &["Male1"][..]),
            ("TNali", "epiccustommodels.u", &["tnalimesh", "TNali"][..]),
            ("TCowMesh", "epiccustommodels.u", &["TCowMesh"][..]),
            (
                "SkaarjTrooper",
                "UnrealI.u",
                &["sktrooper", "SkaarjTrooper"][..],
            ),
        ];

        println!(
            "\n{:<14} {:<7} {:<12} {:>5} {:>4} {:>5} {:>8} {:>8} {:>8} {:>7} {:>7} {:>6} {:>6} {:>7} {:>5} {:>5}",
            "Char",
            "Arch",
            "Preset",
            "Bones",
            "Aux",
            "Morph",
            "MeanUU",
            "P95UU",
            "MaxUU",
            "Mean%H",
            "Stretch",
            "Jnt%H",
            "MaxJ%",
            "WtL1",
            "XLimb",
            "Flips"
        );
        println!("{}", "-".repeat(134));

        for (label_name, pkg_name, aliases, psk_opt) in
            tier1.into_iter().map(|(n, p, o)| (n, p, vec![n], o)).chain(
                tier2
                    .into_iter()
                    .map(|(n, p, al)| (n, p, al.to_vec(), None)),
            )
        {
            let Some(pkg_path) = resolve_pkg_ci(&ut99_sys, pkg_name) else {
                println!("{label_name:<14} SKIPPED ({pkg_name} not found)");
                continue;
            };
            let pkg_bytes = std::fs::read(&pkg_path).expect("read UE1 pkg");
            let pkg = Package::parse(&pkg_bytes).expect("parse UE1 pkg");
            let Some(export) = aliases
                .iter()
                .find_map(|a| ue1::find_vertex_mesh(&pkg, Some(a)).ok())
            else {
                println!("{label_name:<14} SKIPPED (export not found in {pkg_name})");
                continue;
            };
            let pc_mesh =
                ue1::read_vertex_mesh_export(&pkg, export, &pkg_bytes).expect("read vertex mesh");

            let oracle_char = psk_opt.and_then(|psk_name| {
                let p = ps2_dir.join(psk_name);
                let bytes = std::fs::read(p).ok()?;
                let stem = psk_name.trim_end_matches(".PSK");
                let mesh = psk::read_psk(stem, &bytes).ok()?;
                let mut c = IrCharacter::new(stem);
                c.skeleton = mesh.skeleton.clone();
                c.mesh = mesh;
                c.sync_mesh_skeleton();
                Some(c)
            });

            let welded = weld::WeldedMesh::from_mesh(&pc_mesh).expect("weld");
            let (arch, bind_f) = auto_rig::detect_archetype(&welded);

            for preset in [
                SkeletalBakePreset::GameReady,
                SkeletalBakePreset::HighFidelity,
                SkeletalBakePreset::Lossless,
            ] {
                let opts = VertexToSkeletalOptions::for_preset(preset);
                let (baked, r) = bake_vertex_to_skeletal(&pc_mesh, &opts).expect("blind bake");
                let oracle_cmp = oracle_char
                    .as_ref()
                    .map(|oc| evaluate_against_oracle(&pc_mesh, &baked, oc).expect("oracle eval"));
                let (j_mean, j_max, wt_l1, xlimb) = match &oracle_cmp {
                    Some(o) => (
                        format!("{:>5.2}%", o.mean_joint_error_pct_height),
                        format!("{:>5.2}%", o.max_joint_error_pct_height),
                        format!("{:>7.3}", o.skin_weight_l1_error),
                        format!("{:>5}", o.cross_limb_violations),
                    ),
                    None => (
                        "   n/a".into(),
                        "   n/a".into(),
                        "    n/a".into(),
                        "  n/a".into(),
                    ),
                };
                println!(
                    "{:<14} {:<7} {:<12} {:>5} {:>4} {:>5} {:>8.3} {:>8.3} {:>8.3} {:>6.3}% {:>7.3} {} {} {} {} {:>5}  (bf={}, worst={}[{}])",
                    label_name,
                    format!("{arch:?}"),
                    format!("{preset:?}"),
                    r.bone_count,
                    r.aux_bone_count,
                    r.residual_morph_count,
                    r.mean_error_uu,
                    r.p95_error_uu,
                    r.max_error_uu,
                    r.mean_error_pct_height,
                    r.max_edge_stretch,
                    j_mean,
                    j_max,
                    wt_l1,
                    xlimb,
                    r.flip_count,
                    bind_f,
                    r.worst_sequence,
                    r.worst_frame,
                );
            }
        }
    }

    #[test]
    fn rejects_non_finite_mesh_positions_and_morph_deltas() {
        let (mut vm_pos, _) = synthetic_3bone_mesh_and_ref();
        vm_pos.vertices[0].position[1] = f32::NAN;
        let err = weld::WeldedMesh::from_mesh(&vm_pos).unwrap_err();
        assert!(matches!(err, ParseError::InvalidData { .. }), "{err:?}");

        let (mut vm_delta, _) = synthetic_3bone_mesh_and_ref();
        vm_delta.morph_targets[0].position_deltas[0][2] = f32::INFINITY;
        let opts = VertexToSkeletalOptions::for_preset(SkeletalBakePreset::GameReady);
        let err = bake_vertex_to_skeletal(&vm_delta, &opts).unwrap_err();
        assert!(matches!(err, ParseError::InvalidData { .. }), "{err:?}");
    }

    #[test]
    fn handles_cyclic_and_oob_reference_skeleton_safely() {
        let (vm, mut ref_char) = synthetic_3bone_mesh_and_ref();

        // Cycle between bones 1 <-> 2.
        ref_char.mesh.skeleton.bones[1].parent = 2;
        ref_char.mesh.skeleton.bones[2].parent = 1;
        let mut opts = VertexToSkeletalOptions::for_preset(SkeletalBakePreset::GameReady);
        opts.reference_rig = Some(ref_char.clone());
        let err = bake_with_reference_rig(&vm, &opts).unwrap_err();
        assert!(matches!(err, ParseError::InvalidData { .. }), "{err:?}");

        // Out-of-bounds parent on a bone.
        ref_char.mesh.skeleton.bones[1].parent = 0;
        ref_char.mesh.skeleton.bones[2].parent = 99;
        opts.reference_rig = Some(ref_char.clone());
        let err = bake_with_reference_rig(&vm, &opts).unwrap_err();
        assert!(matches!(err, ParseError::InvalidData { .. }), "{err:?}");

        // Also exercise internal cycle-breaking helpers directly.
        let mut cyclic_skel = IrSkeleton::new();
        cyclic_skel.add_bone(IrBone::new("Dummy_0", 1));
        cyclic_skel.add_bone(IrBone::new("Dummy_1", 0));
        cyclic_skel.add_bone(IrBone::new("Oob_2", 99));
        let (collapse, allowed) = ref_fit::build_bone_collapse(&cyclic_skel);
        assert_eq!(collapse.len(), 3);
        assert_eq!(allowed.len(), 3);

        let welded = weld::WeldedMesh::from_mesh(&vm).unwrap();
        let dummy_rig = ref_fit::RigTransferOutput {
            skeleton: cyclic_skel,
            bind_globals: vec![(MAT3_IDENTITY, [0.0; 3]); 3],
            bind_positions: welded.frames[0].clone(),
            bind_frame: 0,
            weights: vec![vec![(0, 1.0)]; welded.vert_count()],
            bone_poses: vec![vec![(MAT3_IDENTITY, [0.0; 3]); welded.frame_count()]; 3],
            bone_side: vec![0; 3],
            bone_dist: vec![vec![0; 3]; 3],
            skin_allowed: vec![true; 3],
            oracle: ref_fit::RefOracleData {
                oracle_joint_names: Vec::new(),
                oracle_joints_pc: Vec::new(),
                oracle_weights: Vec::new(),
                shared_uv_atlas: false,
                median_uv_distance: 1.0,
            },
        };
        let meta = ssdr::build_tree_meta(&dummy_rig);
        assert_eq!(meta.topo_order.len(), 3);
    }

    #[test]
    fn lossless_preskinning_morphs_reconstruct_rotated_squish_and_preserve_sequences() {
        let (mut vm, ref_char) = synthetic_3bone_mesh_and_ref();
        // Rebuild frames so frame 2 has BOTH a large 65-deg rotation AND non-rigid squish,
        // while frames 1 and 3 remain purely rigid.
        let bind_g = eval_fk(&ref_char.skeleton, None);
        let poses_deg = [
            (0.0f32, 0.0f32, false),
            (25.0, 15.0, false),
            (65.0, 40.0, true), // rotated + squished simultaneously
            (-20.0, -10.0, false),
        ];
        let mut frames = Vec::with_capacity(poses_deg.len());
        let mut wtris = Vec::with_capacity(poses_deg.len());
        for &(a1, a2, squish) in &poses_deg {
            let r1 = rot_z(a1);
            let t1 = [0.0f32, 0.0, 20.0];
            let r2 = super::procrustes::mat3_mul(&r1, &rot_y(a2));
            let off2 = mat3_mul_vec(&r1, [0.0, 0.0, 20.0]);
            let t2 = [t1[0] + off2[0], t1[1] + off2[1], t1[2] + off2[2]];
            let xfs = [(MAT3_IDENTITY, [0.0; 3]), (r1, t1), (r2, t2)];
            let mut pts = Vec::with_capacity(ref_char.mesh.vertices.len());
            for v in &ref_char.mesh.vertices {
                let b = v.influences[0].bone as usize;
                let rel = [
                    v.position[0] - bind_g[b].1[0],
                    v.position[1] - bind_g[b].1[1],
                    v.position[2] - bind_g[b].1[2],
                ];
                let mut local_p = rel;
                if squish && b == 2 && v.position[2] > 48.0 {
                    local_p[0] *= 2.0;
                    local_p[1] *= 2.0;
                }
                let rp = mat3_mul_vec(&xfs[b].0, local_p);
                pts.push([
                    rp[0] + xfs[b].1[0],
                    rp[1] + xfs[b].1[1],
                    rp[2] + xfs[b].1[2],
                ]);
            }
            frames.push(pts);
            let wp = xfs[1].1;
            let fwd = mat3_mul_vec(&xfs[1].0, [10.0, 0.0, 0.0]);
            let dn = mat3_mul_vec(&xfs[1].0, [0.0, 0.0, -5.0]);
            wtris.push([
                wp,
                [wp[0] + fwd[0], wp[1] + fwd[1], wp[2] + fwd[2]],
                [wp[0] + dn[0], wp[1] + dn[1], wp[2] + dn[2]],
            ]);
        }

        vm.vertices
            .iter_mut()
            .zip(&frames[0])
            .for_each(|(v, &p)| v.position = p);
        vm.weapon_triangle_frames = wtris;
        vm.morph_targets.clear();
        for f in 1..frames.len() {
            let deltas = frames[f]
                .iter()
                .zip(&frames[0])
                .map(|(p, p0)| [p[0] - p0[0], p[1] - p0[1], p[2] - p0[2]])
                .collect();
            vm.morph_targets.push(IrMorphTarget {
                name: format!("frame_{f}"),
                position_deltas: deltas,
            });
        }
        vm.morph_sequences = vec![IrMorphSequence {
            name: "SwingSquish".into(),
            start_frame: 0,
            num_frames: frames.len() as u32,
            rate: 15.0,
        }];

        let mut opts = VertexToSkeletalOptions::for_preset(SkeletalBakePreset::Lossless);
        opts.max_bones = Some(3);
        opts.reference_rig = Some(ref_char);
        let (baked, report) = bake_with_reference_rig(&vm, &opts).unwrap();

        // Dense morph targets (`frame_1..frame_3`) with only 1 nonzero residual frame (`frame_2`).
        assert_eq!(baked.mesh.morph_targets.len(), frames.len() - 1);
        assert_eq!(report.residual_morph_count, 1);
        assert_eq!(baked.mesh.morph_sequences, vm.morph_sequences);
        assert!(
            report.max_error_uu <= opts.residual_threshold_uu + 1e-4,
            "{report:?}"
        );

        // Below-threshold frames 1 and 3 carry exact zero deltas.
        for zero_idx in [0usize, 2usize] {
            assert!(
                baked.mesh.morph_targets[zero_idx]
                    .position_deltas
                    .iter()
                    .all(|&d| d == [0.0, 0.0, 0.0]),
                "expected zero morph deltas at index {zero_idx}"
            );
        }

        // Verify glTF pre-skinning evaluation `LBS(bind + delta_pre)` at frame 2 matches exact `frames[2]`.
        let n_bones = baked.skeleton.bones.len();
        let bind_out = eval_fk(&baked.skeleton, None);
        let locals_f2: Vec<_> = (0..n_bones)
            .map(|b| {
                let tr = &baked.animations[0].tracks[b];
                (tr.rotations[2], tr.translations[2])
            })
            .collect();
        let pose_f2 = eval_fk(&baked.skeleton, Some(&locals_f2));
        let pre_morphed_bind: Vec<[f32; 3]> = baked
            .mesh
            .vertices
            .iter()
            .zip(&baked.mesh.morph_targets[1].position_deltas)
            .map(|(v, &d)| {
                [
                    v.position[0] + d[0],
                    v.position[1] + d[1],
                    v.position[2] + d[2],
                ]
            })
            .collect();
        let infs: Vec<Vec<(usize, f32)>> = baked
            .mesh
            .vertices
            .iter()
            .map(|v| {
                v.influences
                    .iter()
                    .map(|i| (i.bone as usize, i.weight))
                    .collect()
            })
            .collect();
        let lbs_pre = super::procrustes::eval_lbs(&pre_morphed_bind, &infs, &bind_out, &pose_f2);
        for (i, (&got, &want)) in lbs_pre.iter().zip(&frames[2]).enumerate() {
            let err = weld::dist3(got, want);
            assert!(
                err < 1e-3,
                "vert {i} pre-skinning LBS mismatch: err={err}, got={got:?}, want={want:?}"
            );
        }

        // Verify `delta_pre` actually inverted the ~65-deg bone rotation (differs from post-skinning delta).
        let lbs_unmorphed = super::procrustes::eval_lbs_mesh(&baked.mesh, &bind_out, &pose_f2);
        let max_pre_vs_post = baked.mesh.morph_targets[1]
            .position_deltas
            .iter()
            .zip(lbs_unmorphed.iter().zip(&frames[2]))
            .map(|(&d_pre, (&lbs_p, &want))| {
                let d_post = [want[0] - lbs_p[0], want[1] - lbs_p[1], want[2] - lbs_p[2]];
                weld::dist3(d_pre, d_post)
            })
            .fold(0.0f32, f32::max);
        assert!(
            max_pre_vs_post > 1.0,
            "expected pre-skinning delta to differ from post-skinning under 65-deg rotation, got {max_pre_vs_post}"
        );

        // The correction must play in the same clip as the bone motion.
        let doc = crate::export::gltf::export_character(&baked, "test.bin").expect("gltf export");
        assert_eq!(doc.stats.animation_count, 1);
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        let clips = json["animations"].as_array().unwrap();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0]["name"], "SwingSquish");
        let channels = clips[0]["channels"].as_array().unwrap();
        for path in ["rotation", "translation", "weights"] {
            assert!(channels.iter().any(|c| c["target"]["path"] == path));
        }
        let weights = channels
            .iter()
            .find(|c| c["target"]["path"] == "weights")
            .unwrap();
        let sampler = &clips[0]["samplers"][weights["sampler"].as_u64().unwrap() as usize];
        let output = &json["accessors"][sampler["output"].as_u64().unwrap() as usize];
        assert_eq!(
            output["count"],
            frames.len() * baked.mesh.morph_targets.len()
        );
        let view = &json["bufferViews"][output["bufferView"].as_u64().unwrap() as usize];
        let at = view["byteOffset"].as_u64().unwrap() as usize + (2 * 3 + 1) * 4;
        assert_eq!(&doc.bin[at..at + 4], &1.0f32.to_le_bytes());
    }
}
