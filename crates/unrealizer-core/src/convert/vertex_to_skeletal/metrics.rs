// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Reconstruction quality, kinematic sanity, and reference-oracle metrics.

use std::collections::HashMap;

use crate::error::Result;
use crate::ir::{IrCharacter, IrSkeletalMesh, IrSkeleton};

use super::procrustes::{eval_fk, eval_lbs, mat3_det, quat_dot};
use super::ref_fit::{
    classify_bone_sides, skeleton_tree_distances, transfer_oracle_correspondence, RigTransferOutput,
};
use super::weld::{bounds, dist3, WeldedMesh};

/// Comparison metrics against the Mode 1 reference rig (`ref_rig`).
#[derive(Debug, Clone)]
pub struct OracleComparison {
    pub shared_uv_atlas: bool,
    pub median_uv_distance: f32,
    pub matched_joint_count: usize,
    pub mean_joint_error_pct_height: f32,
    pub max_joint_error_pct_height: f32,
    pub skin_weight_l1_error: f32,
    pub cross_limb_violations: usize,
}

/// Complete quantitative quality report for a vertex-to-skeletal conversion.
#[derive(Debug, Clone)]
pub struct SkeletalBakeReport {
    pub bone_count: usize,
    pub aux_bone_count: usize,
    pub residual_morph_count: usize,
    pub mean_error_uu: f32,
    pub p95_error_uu: f32,
    pub max_error_uu: f32,
    pub mean_error_pct_height: f32,
    pub max_edge_stretch: f32,
    pub worst_sequence: String,
    pub worst_frame: usize,
    pub flip_count: usize,
    pub oracle_metrics: Option<OracleComparison>,
}

/// Evaluate the exported [`IrCharacter`] directly via IR FK + LBS + sparse
/// residual morph targets against every frame of `welded`.
pub fn evaluate_bake_report(
    orig_mesh: &IrSkeletalMesh,
    welded: &WeldedMesh,
    character: &IrCharacter,
    rig: &RigTransferOutput,
    aux_bone_count: usize,
) -> SkeletalBakeReport {
    let bone_count = character.skeleton.bones.len();
    let nw = welded.vert_count();
    let bind_g = eval_fk(&character.skeleton, None);

    // Extract welded bind vertices and influences directly from exported `character.mesh`.
    let mut bind_verts = Vec::with_capacity(nw);
    let mut bind_infs = Vec::with_capacity(nw);
    for wedges in &welded.vert_to_wedges {
        let rep = wedges[0];
        let v = &character.mesh.vertices[rep];
        bind_verts.push(v.position);
        bind_infs.push(
            v.influences
                .iter()
                .map(|i| (i.bone as usize, i.weight))
                .collect::<Vec<(usize, f32)>>(),
        );
    }

    let (b_lo, b_hi) = bounds(&bind_verts);
    let height = (b_hi[2] - b_lo[2]).max(1e-4);
    let bind_edge_len: Vec<f32> = welded
        .edges
        .iter()
        .map(|&(u, v)| dist3(bind_verts[u], bind_verts[v]))
        .collect();

    // Map `frame_<f>` sparse morph targets by global frame index.
    let mut morph_by_frame: HashMap<usize, &[[f32; 3]]> = HashMap::new();
    for mt in &character.mesh.morph_targets {
        if let Some(idx) = mt
            .name
            .strip_prefix("frame_")
            .and_then(|s| s.parse::<usize>().ok())
        {
            if mt.position_deltas.len() == character.mesh.vertices.len() {
                morph_by_frame.insert(idx, &mt.position_deltas);
            }
        }
    }

    let mut all_errors: Vec<f32> = Vec::new();
    let mut max_error_uu = 0.0f32;
    let mut max_edge_stretch = 1.0f32;
    let mut worst_sequence = String::new();
    let mut worst_frame = 0usize;
    let mut flip_count = 0usize;

    // Build `(seq_idx, start_global_frame)` pairs matching `tracks::build_character`.
    let seq_starts: Vec<usize> = if orig_mesh.morph_sequences.is_empty() {
        vec![0]
    } else {
        orig_mesh
            .morph_sequences
            .iter()
            .filter(|s| {
                let st = s.start_frame as usize;
                let cnt = s.num_frames as usize;
                st < welded.frame_count() && cnt > 0
            })
            .map(|s| s.start_frame as usize)
            .collect()
    };

    let mut seen = vec![false; welded.frame_count()];
    for (si, seq) in character.animations.iter().enumerate() {
        let start_global = seq_starts.get(si).copied().unwrap_or(0);
        let n_seq_frames =
            (seq.num_frames.max(0) as usize).min(welded.frame_count().saturating_sub(start_global));

        // Build track lookup by bone index & count quaternion sign flips.
        let mut track_by_bone = vec![None; bone_count];
        for tr in &seq.tracks {
            if tr.bone < bone_count {
                track_by_bone[tr.bone] = Some(tr);
                for k in 1..tr.rotations.len() {
                    if quat_dot(tr.rotations[k - 1], tr.rotations[k]) < 0.0 {
                        flip_count += 1;
                    }
                }
            }
        }

        for k in 0..n_seq_frames {
            let gf = start_global + k;
            if seen[gf] {
                continue;
            }
            seen[gf] = true;
            let locals: Vec<([f32; 4], [f32; 3])> = (0..bone_count)
                .map(|b| {
                    if let Some(tr) = track_by_bone[b] {
                        let q = tr
                            .rotations
                            .get(k)
                            .copied()
                            .unwrap_or(character.skeleton.bones[b].bind_rotation);
                        let t = tr
                            .translations
                            .get(k)
                            .copied()
                            .unwrap_or(character.skeleton.bones[b].bind_translation);
                        (q, t)
                    } else {
                        let bone = &character.skeleton.bones[b];
                        (bone.bind_rotation, bone.bind_translation)
                    }
                })
                .collect();

            let pose_g = eval_fk(&character.skeleton, Some(&locals));
            for &(rm, _) in &pose_g {
                if mat3_det(&rm) <= 0.0 {
                    flip_count += 1;
                }
            }

            let pred = if let Some(deltas) = morph_by_frame.get(&gf) {
                let morphed_bind: Vec<[f32; 3]> = bind_verts
                    .iter()
                    .zip(&welded.vert_to_wedges)
                    .map(|(&bp, wedges)| {
                        let d = deltas[wedges[0]];
                        [bp[0] + d[0], bp[1] + d[1], bp[2] + d[2]]
                    })
                    .collect();
                eval_lbs(&morphed_bind, &bind_infs, &bind_g, &pose_g)
            } else {
                eval_lbs(&bind_verts, &bind_infs, &bind_g, &pose_g)
            };

            for (vi, (&p, &t)) in pred.iter().zip(&welded.frames[gf]).enumerate() {
                let err = dist3(p, t);
                all_errors.push(err);
                if err > max_error_uu {
                    max_error_uu = err;
                    worst_sequence = seq.name.clone();
                    worst_frame = gf;
                }
                let _ = vi;
            }

            for (ei, &(u, v)) in welded.edges.iter().enumerate() {
                let d0 = bind_edge_len[ei];
                if d0 < 0.25 {
                    continue;
                }
                let d1 = dist3(pred[u], pred[v]);
                let ratio = d1 / d0;
                if ratio > max_edge_stretch {
                    max_edge_stretch = ratio;
                }
            }
        }
    }

    let mean_error_uu = if all_errors.is_empty() {
        0.0
    } else {
        (all_errors.iter().map(|&e| e as f64).sum::<f64>() / all_errors.len() as f64) as f32
    };
    let p95_error_uu = if all_errors.is_empty() {
        0.0
    } else {
        all_errors.sort_by(|a, b| a.total_cmp(b));
        let idx = ((all_errors.len() as f64 * 0.95) as usize).min(all_errors.len() - 1);
        all_errors[idx]
    };
    let mean_error_pct_height = (mean_error_uu / height) * 100.0;

    // Evaluate oracle comparison against `rig.oracle` matched by bone name.
    let oracle_metrics = if rig.oracle.oracle_joint_names.is_empty() {
        None
    } else {
        let mut joint_errs = Vec::with_capacity(rig.oracle.oracle_joints_pc.len());
        for (jname, &jpos) in rig
            .oracle
            .oracle_joint_names
            .iter()
            .zip(&rig.oracle.oracle_joints_pc)
        {
            if let Some(b) = character.skeleton.bone_index(jname) {
                let d = dist3(bind_g[b].1, jpos);
                joint_errs.push((d / height) * 100.0);
            }
        }
        let oracle_count = joint_errs.len();
        let mean_joint_error_pct_height = if joint_errs.is_empty() {
            0.0
        } else {
            joint_errs.iter().sum::<f32>() / joint_errs.len() as f32
        };
        let max_joint_error_pct_height = joint_errs.iter().copied().fold(0.0f32, f32::max);

        let mut l1_sum = 0.0f64;
        let mut cross_limb_violations = 0usize;
        for (u, infs) in bind_infs.iter().enumerate() {
            let mut map_out: HashMap<usize, f32> = HashMap::new();
            for &(b, w) in infs {
                *map_out.entry(b).or_insert(0.0) += w;
            }
            let mut map_ref: HashMap<usize, f32> = HashMap::new();
            if let Some(ow) = rig.oracle.oracle_weights.get(u) {
                for &(b, w) in ow {
                    *map_ref.entry(b).or_insert(0.0) += w;
                }
            }
            let mut keys: Vec<usize> = map_out.keys().chain(map_ref.keys()).copied().collect();
            keys.sort_unstable();
            keys.dedup();
            let l1: f32 = keys
                .iter()
                .map(|k| {
                    (map_out.get(k).copied().unwrap_or(0.0)
                        - map_ref.get(k).copied().unwrap_or(0.0))
                    .abs()
                })
                .sum();
            l1_sum += l1 as f64;

            if has_cross_limb_violation(infs, &rig.bone_side, &rig.bone_dist) {
                cross_limb_violations += 1;
            }
        }
        let skin_weight_l1_error = (l1_sum / nw.max(1) as f64) as f32;

        Some(OracleComparison {
            shared_uv_atlas: rig.oracle.shared_uv_atlas,
            median_uv_distance: rig.oracle.median_uv_distance,
            matched_joint_count: oracle_count,
            mean_joint_error_pct_height,
            max_joint_error_pct_height,
            skin_weight_l1_error,
            cross_limb_violations,
        })
    };

    let residual_morph_count = character
        .mesh
        .morph_targets
        .iter()
        .filter(|mt| {
            mt.position_deltas
                .iter()
                .any(|d| d[0] != 0.0 || d[1] != 0.0 || d[2] != 0.0)
        })
        .count();

    SkeletalBakeReport {
        bone_count,
        aux_bone_count,
        residual_morph_count,
        mean_error_uu,
        p95_error_uu,
        max_error_uu,
        mean_error_pct_height,
        max_edge_stretch,
        worst_sequence,
        worst_frame,
        flip_count,
        oracle_metrics,
    }
}

const MAJOR_ORACLE_JOINTS: &[&str] = &[
    "Bip01 Neck",
    "Bip01 Head",
    "Bip01 L UpperArm",
    "Bip01 L Forearm",
    "Bip01 L Hand",
    "Bip01 R UpperArm",
    "Bip01 R Forearm",
    "Bip01 R Hand",
    "Bip01 L Thigh",
    "Bip01 L Calf",
    "Bip01 L Foot",
    "Bip01 R Thigh",
    "Bip01 R Calf",
    "Bip01 R Foot",
];

/// Score a blind or fitted [`IrCharacter`] directly against a reference oracle
/// rig (`oracle_ref`, e.g. UT99 PS2 `.PSK`), comparing inferred major joint
/// centers in the same articulated pose (`transfer.best_frame`) and canonicalized
/// per-vertex skin weights.
pub fn evaluate_against_oracle(
    orig_mesh: &IrSkeletalMesh,
    baked: &IrCharacter,
    oracle_ref: &IrCharacter,
) -> Result<OracleComparison> {
    let welded = WeldedMesh::from_mesh(orig_mesh)?;
    let transfer = transfer_oracle_correspondence(&welded, &oracle_ref.mesh, 4, false)?;
    let nw = welded.vert_count();
    let (lo, hi) = bounds(&welded.frames[transfer.best_frame]);
    let height = (hi[2] - lo[2]).max(1e-4);

    // Evaluate both `baked` and an oracle Mode-1 fit in the exact same pose (`best_frame`),
    // so characters whose PC animations have no bind T/A-pose (`SGirl`/`FCommando` `Taunt1`)
    // compare raised arms cleanly against raised PS2 arms rather than static PSK A-pose.
    let mut oracle_opts =
        super::VertexToSkeletalOptions::for_preset(super::SkeletalBakePreset::GameReady);
    oracle_opts.reference_rig = Some(oracle_ref.clone());
    let (oracle_posed, _) = super::bake_with_reference_rig(orig_mesh, &oracle_opts)?;
    let oracle_locals = locals_at_global_frame(
        orig_mesh,
        &oracle_posed,
        transfer.best_frame,
        welded.frame_count(),
    );
    let oracle_g = eval_fk(&oracle_posed.skeleton, oracle_locals.as_deref());

    let locals_at_ref =
        locals_at_global_frame(orig_mesh, baked, transfer.best_frame, welded.frame_count());
    let baked_g = eval_fk(&baked.skeleton, locals_at_ref.as_deref());

    let baked_ci: HashMap<String, usize> = baked
        .skeleton
        .bones
        .iter()
        .enumerate()
        .map(|(i, b)| (b.name.to_ascii_lowercase(), i))
        .collect();
    let ref_ci: HashMap<String, usize> = oracle_posed
        .skeleton
        .bones
        .iter()
        .enumerate()
        .map(|(i, b)| (b.name.to_ascii_lowercase(), i))
        .collect();

    let mut joint_errs = Vec::new();
    for &jname in MAJOR_ORACLE_JOINTS {
        let jl = jname.to_ascii_lowercase();
        if let (Some(&bb), Some(&rb)) = (baked_ci.get(&jl), ref_ci.get(&jl)) {
            let d = dist3(baked_g[bb].1, oracle_g[rb].1);
            joint_errs.push((d / height) * 100.0);
        }
    }
    if joint_errs.is_empty() {
        for (rb, bone) in oracle_posed.skeleton.bones.iter().enumerate() {
            let jl = bone.name.to_ascii_lowercase();
            if let Some(&bb) = baked_ci.get(&jl) {
                let d = dist3(baked_g[bb].1, oracle_g[rb].1);
                joint_errs.push((d / height) * 100.0);
            }
        }
    }

    let matched_joint_count = joint_errs.len();
    let mean_joint_error_pct_height = if joint_errs.is_empty() {
        0.0
    } else {
        joint_errs.iter().sum::<f32>() / joint_errs.len() as f32
    };
    let max_joint_error_pct_height = joint_errs.iter().copied().fold(0.0f32, f32::max);

    let baked_side = classify_bone_sides(&baked.skeleton);
    let baked_dist = skeleton_tree_distances(&baked.skeleton);

    let mut l1_sum = 0.0f64;
    let mut cross_limb_violations = 0usize;
    for (u, wedges) in welded.vert_to_wedges.iter().enumerate() {
        let rep = wedges[0];
        let baked_infs: Vec<(usize, f32)> = baked
            .mesh
            .vertices
            .get(rep)
            .map(|v| {
                v.influences
                    .iter()
                    .map(|i| (i.bone as usize, i.weight))
                    .collect()
            })
            .unwrap_or_default();

        let mut map_out: HashMap<String, f32> = HashMap::new();
        for &(b, w) in &baked_infs {
            let cname = canonical_oracle_bone_name(&baked.skeleton, b);
            *map_out.entry(cname).or_insert(0.0) += w;
        }
        let mut map_ref: HashMap<String, f32> = HashMap::new();
        if let Some(ow) = transfer.oracle_weights.get(u) {
            for &(b, w) in ow {
                let cname = canonical_oracle_bone_name(&oracle_ref.mesh.skeleton, b);
                *map_ref.entry(cname).or_insert(0.0) += w;
            }
        }
        let mut keys: Vec<String> = map_out.keys().chain(map_ref.keys()).cloned().collect();
        keys.sort();
        keys.dedup();
        let l1: f32 = keys
            .iter()
            .map(|k| {
                (map_out.get(k).copied().unwrap_or(0.0) - map_ref.get(k).copied().unwrap_or(0.0))
                    .abs()
            })
            .sum();
        l1_sum += l1 as f64;

        if has_cross_limb_violation(&baked_infs, &baked_side, &baked_dist) {
            cross_limb_violations += 1;
        }
    }
    let skin_weight_l1_error = (l1_sum / nw.max(1) as f64) as f32;

    Ok(OracleComparison {
        shared_uv_atlas: transfer.shared_uv_atlas,
        median_uv_distance: transfer.median_uv_distance,
        matched_joint_count,
        mean_joint_error_pct_height,
        max_joint_error_pct_height,
        skin_weight_l1_error,
        cross_limb_violations,
    })
}

fn has_cross_limb_violation(
    infs: &[(usize, f32)],
    bone_side: &[i8],
    bone_dist: &[Vec<usize>],
) -> bool {
    for i in 0..infs.len() {
        for j in (i + 1)..infs.len() {
            let b1 = infs[i].0;
            let b2 = infs[j].0;
            if b1 < bone_side.len() && b2 < bone_side.len() {
                let opp =
                    bone_side[b1] != 0 && bone_side[b2] != 0 && bone_side[b1] != bone_side[b2];
                if opp || bone_dist[b1][b2] >= 4 {
                    return true;
                }
            }
        }
    }
    false
}

fn canonical_oracle_bone_name(skel: &IrSkeleton, mut b: usize) -> String {
    let n = skel.bones.len();
    let mut visited = vec![false; n];
    while b < n && !visited[b] && skel.bones[b].name.starts_with("Aux_") {
        visited[b] = true;
        let p = skel.bones[b].parent;
        if p < 0 || p as usize >= n || p as usize == b || visited[p as usize] {
            break;
        }
        b = p as usize;
    }
    let nl = skel
        .bones
        .get(b)
        .map_or_else(String::new, |bone| bone.name.to_ascii_lowercase());
    if nl == "bip01" {
        "bip01 pelvis".into()
    } else if nl == "bip01 neck1" {
        "bip01 neck".into()
    } else if nl.starts_with("bip01 ponytail") {
        "bip01 head".into()
    } else if nl.starts_with("bip01 l finger") {
        "bip01 l hand".into()
    } else if nl.starts_with("bip01 r finger") {
        "bip01 r hand".into()
    } else if nl.starts_with("bip01 l toe") {
        "bip01 l foot".into()
    } else if nl.starts_with("bip01 r toe") {
        "bip01 r foot".into()
    } else if nl == "bone_l_shoulder" || nl == "bone l shoulder" {
        "bip01 l upperarm".into()
    } else if nl == "bone_r_shoulder" || nl == "bone r shoulder" {
        "bip01 r upperarm".into()
    } else {
        nl
    }
}

fn locals_at_global_frame(
    orig_mesh: &IrSkeletalMesh,
    baked: &IrCharacter,
    global_frame: usize,
    f_count: usize,
) -> Option<Vec<([f32; 4], [f32; 3])>> {
    let n_bones = baked.skeleton.bones.len();
    let (seq_idx, local_k) = if orig_mesh.morph_sequences.is_empty() {
        (0, global_frame)
    } else {
        let valid_seqs: Vec<_> = orig_mesh
            .morph_sequences
            .iter()
            .filter(|s| (s.start_frame as usize) < f_count && s.num_frames > 0)
            .collect();
        if valid_seqs.is_empty() {
            (0, global_frame)
        } else {
            valid_seqs.iter().enumerate().find_map(|(si, s)| {
                let st = s.start_frame as usize;
                let end = st.saturating_add(s.num_frames as usize).min(f_count);
                if global_frame < end {
                    global_frame.checked_sub(st).map(|lk| (si, lk))
                } else {
                    None
                }
            })?
        }
    };

    let seq = baked.animations.get(seq_idx)?;
    let mut by_bone = vec![None; n_bones];
    for tr in &seq.tracks {
        if tr.bone < n_bones {
            by_bone[tr.bone] = Some(tr);
        }
    }
    let locals = (0..n_bones)
        .map(|b| {
            let bone = &baked.skeleton.bones[b];
            if let Some(tr) = by_bone[b] {
                let q = tr
                    .rotations
                    .get(local_k)
                    .copied()
                    .unwrap_or(bone.bind_rotation);
                let t = tr
                    .translations
                    .get(local_k)
                    .copied()
                    .unwrap_or(bone.bind_translation);
                (q, t)
            } else {
                (bone.bind_rotation, bone.bind_translation)
            }
        })
        .collect();
    Some(locals)
}
