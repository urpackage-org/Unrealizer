// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Stage D: Unified quantitative precision gate for cross-engine character
//! ports (seam tear, edge stretch, triangle inversion, cross-limb leakage,
//! quaternion continuity, loop seam closure, and weapon barrel aim).

use std::collections::HashSet;

use crate::convert::vertex_to_skeletal::procrustes::{
    eval_lbs_mesh, mat3_det, mat3_mul, mat3_mul_vec, mat3_transpose, quat_dot, Transform3,
};
use crate::ir::{IrAnimSequence, IrSkeletalMesh};

use super::collapse::{classify_body_side, BodySide};
use super::convention::{
    eval_world_bind_transforms, eval_world_frame_transforms, quat_angle_deg, safe_topo_order,
    vec3_cross, vec3_dist, vec3_dot, vec3_len, vec3_normalize, vec3_sub, SkeletonConvention,
};
use super::rebind::build_bind_weld_groups;

/// Thresholds and optional targets for [`evaluate_precision_port_with_options`].
#[derive(Debug, Clone)]
pub struct PrecisionGateOptions {
    /// Spatial-hash weld epsilon (UU) used to detect UV/material seam groups.
    pub weld_eps: f32,
    /// Maximum allowed seam tear (UU) across welded wedges (`<= 1e-4` default).
    pub max_seam_tear_uu: f32,
    /// Strict maximum allowed bind-pose edge stretch ratio (`<= 1.001` default).
    pub max_bind_edge_stretch: f32,
    /// Maximum allowed 99th-percentile animated edge stretch ratio on the worst sampled frame.
    pub max_anim_p99_edge_stretch: f32,
    /// Maximum allowed ratio of flipped bind-pose triangle area on the worst sampled frame.
    pub max_anim_flipped_area_ratio: f32,
    /// Maximum allowed loop endpoint seam angle in degrees.
    pub max_loop_seam_deg: f32,
    /// Minimum required weapon barrel dot product (`>= 0.90` default).
    pub min_barrel_dot: f32,
    /// Opposite-side bone weight threshold above which a limb vertex triggers a violation.
    pub cross_limb_thresh: f32,
    /// Optional explicit weapon bone index; `None` auto-detects common weapon bones.
    pub weapon_bone: Option<usize>,
    /// Optional expected world-space weapon barrel forward vector (`Idle_Rifle` frame 0).
    pub expected_barrel_dir: Option<[f32; 3]>,
    /// Optional explicit lowercase loop sequence names; `None` uses UT2004 loop defaults.
    pub loop_sequences: Option<HashSet<String>>,
}

impl Default for PrecisionGateOptions {
    fn default() -> Self {
        // Animated defaults are calibrated against unmodified stock UT2004
        // `HumanFemaleA.ukx` (`MercFemaleA`) across `[Idle_Rifle, RunF, Vehicle_Driving]`:
        // stock measures `anim_p99_edge_stretch = 1.959`, `anim_flipped_area_ratio = 1.00%`,
        // `max_loop_seam_deg = 37.08°` (`RunF`); healthy low-poly UE1/UE5 ports reach
        // `3.503` p99 / `2.12%` flipped area under `Vehicle_Driving`.
        Self {
            weld_eps: 1e-4,
            max_seam_tear_uu: 1e-4,
            max_bind_edge_stretch: 1.001,
            max_anim_p99_edge_stretch: 4.0,
            max_anim_flipped_area_ratio: 0.03,
            max_loop_seam_deg: 40.0,
            min_barrel_dot: 0.90,
            cross_limb_thresh: 0.05,
            weapon_bone: None,
            expected_barrel_dir: None,
            loop_sequences: None,
        }
    }
}

/// Quantitative quality report produced by [`evaluate_precision_port`].
#[derive(Debug, Clone, serde::Serialize)]
pub struct PrecisionPortReport {
    pub vertex_count: usize,
    pub seam_group_count: usize,
    pub seam_tear_max_uu: f32,
    pub bind_max_edge_stretch: f32,
    pub bind_flip_count: usize,
    pub anim_p99_edge_stretch: f32,
    pub anim_flipped_area_ratio: f32,
    /// Diagnostic worst-frame raw maximum edge stretch ratio across evaluated poses.
    pub max_edge_stretch: f32,
    /// Diagnostic total inverted/collapsed triangle count across evaluated poses.
    pub flip_count: usize,
    pub reflected_bone_count: usize,
    pub invalid_data_count: usize,
    pub cross_limb_violations: usize,
    pub quat_flips: usize,
    pub max_loop_seam_deg: f32,
    pub barrel_dot: Option<f32>,
    pub passed: bool,
    pub notes: Vec<String>,
}

/// Evaluate all quantitative precision gates on `mesh` and `anims` using
/// default thresholds and optional `expected_barrel_dir`.
pub fn evaluate_precision_port(
    mesh: &IrSkeletalMesh,
    conv: SkeletonConvention,
    anims: &[IrAnimSequence],
    expected_barrel_dir: Option<[f32; 3]>,
) -> PrecisionPortReport {
    let opts = PrecisionGateOptions {
        expected_barrel_dir,
        ..PrecisionGateOptions::default()
    };
    evaluate_precision_port_with_options(mesh, conv, anims, &opts)
}

/// Evaluate all quantitative precision gates with explicit [`PrecisionGateOptions`].
pub fn evaluate_precision_port_with_options(
    mesh: &IrSkeletalMesh,
    conv: SkeletonConvention,
    anims: &[IrAnimSequence],
    opts: &PrecisionGateOptions,
) -> PrecisionPortReport {
    let vertex_count = mesh.vertices.len();
    let n_bones = mesh.skeleton.bones.len();
    let mut notes = Vec::new();
    let mut invalid_data_count = 0usize;
    let mut reflected_bone_count = 0usize;
    let mut can_eval_lbs = true;

    let mut record_invalid = |msg: String| {
        invalid_data_count += 1;
        if notes.len() < 16 {
            notes.push(msg);
        }
    };

    if vertex_count == 0 {
        can_eval_lbs = false;
        record_invalid("mesh has no vertices".to_string());
    }
    if n_bones == 0 {
        can_eval_lbs = false;
        record_invalid("skeleton has no bones".to_string());
    }
    if !opts.weld_eps.is_finite()
        || !opts.max_seam_tear_uu.is_finite()
        || !opts.max_bind_edge_stretch.is_finite()
        || !opts.max_anim_p99_edge_stretch.is_finite()
        || !opts.max_anim_flipped_area_ratio.is_finite()
        || !opts.max_loop_seam_deg.is_finite()
        || !opts.min_barrel_dot.is_finite()
        || !opts.cross_limb_thresh.is_finite()
    {
        record_invalid("gate options contain non-finite threshold".to_string());
    }

    for (vi, v) in mesh.vertices.iter().enumerate() {
        if !v.position.iter().all(|x| x.is_finite()) || !v.normal.iter().all(|x| x.is_finite()) {
            can_eval_lbs = false;
            record_invalid(format!("vertex {vi} has non-finite position/normal"));
        }
        for inf in &v.influences {
            if !inf.weight.is_finite() || inf.weight < 0.0 {
                record_invalid(format!("vertex {vi} has invalid weight {}", inf.weight));
            }
            if (inf.bone as usize) >= n_bones {
                record_invalid(format!(
                    "vertex {vi} references out-of-bounds bone index {}",
                    inf.bone
                ));
            }
        }
    }

    for (ti, tri) in mesh.indices.as_chunks::<3>().0.iter().enumerate() {
        if tri.iter().any(|&idx| (idx as usize) >= vertex_count) {
            record_invalid(format!(
                "triangle {ti} references out-of-bounds vertex index"
            ));
        }
    }
    if !mesh.indices.len().is_multiple_of(3) {
        record_invalid(format!(
            "index buffer length {} is not a multiple of 3",
            mesh.indices.len()
        ));
    }

    let (_, safe_parents) = safe_topo_order(&mesh.skeleton);
    for (bi, bone) in mesh.skeleton.bones.iter().enumerate() {
        if !bone.bind_translation.iter().all(|x| x.is_finite())
            || !bone.bind_rotation.iter().all(|x| x.is_finite())
            || !bone.bind_scale.iter().all(|x| x.is_finite())
        {
            can_eval_lbs = false;
            record_invalid(format!(
                "bone {bi} (`{}`) has non-finite bind transform",
                bone.name
            ));
        } else {
            let scale_det = bone.bind_scale[0] * bone.bind_scale[1] * bone.bind_scale[2];
            if !scale_det.is_finite() || scale_det == 0.0 {
                record_invalid(format!(
                    "bone {bi} (`{}`) has degenerate bind_scale {:?}",
                    bone.name, bone.bind_scale
                ));
            } else if scale_det < 0.0 {
                reflected_bone_count += 1;
            }
        }
        if bone.parent < -1 || bone.parent >= n_bones as i32 {
            record_invalid(format!(
                "bone {bi} (`{}`) has out-of-bounds parent {}",
                bone.name, bone.parent
            ));
        } else if bone.parent >= 0 && safe_parents[bi].is_none() {
            record_invalid(format!(
                "bone {bi} (`{}`) forms a cycle with parent {}",
                bone.name, bone.parent
            ));
        }
    }

    // 1. Seam groups (vertices sharing bind-pose position within `opts.weld_eps`).
    let seam_groups = if can_eval_lbs {
        match collect_seam_groups(mesh, opts.weld_eps) {
            Ok(groups) => groups,
            Err(err) => {
                record_invalid(format!("failed to build weld groups: {err}"));
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    let seam_group_count = seam_groups.len();
    let mut seam_tear_max_uu = 0.0f32;
    for group in &seam_groups {
        let p0 = mesh.vertices[group[0]].position;
        for &wi in &group[1..] {
            let d = vec3_dist(mesh.vertices[wi].position, p0);
            if d.is_finite() {
                seam_tear_max_uu = seam_tear_max_uu.max(d);
            } else {
                record_invalid(format!("non-finite seam distance on vertex {wi}"));
            }
        }
    }

    // 2. Cross-limb weight violations.
    let bone_side: Vec<BodySide> = mesh
        .skeleton
        .bones
        .iter()
        .map(|b| classify_body_side(&b.name))
        .collect();
    let mut cross_limb_violations = 0usize;
    for v in &mesh.vertices {
        let mut left_w = 0.0f32;
        let mut right_w = 0.0f32;
        let mut dom_side = BodySide::Center;
        let mut dom_w = -1.0f32;
        for inf in &v.influences {
            if !inf.weight.is_finite() || inf.weight <= 0.0 {
                continue;
            }
            let side = bone_side
                .get(inf.bone as usize)
                .copied()
                .unwrap_or(BodySide::Center);
            match side {
                BodySide::Left => left_w += inf.weight,
                BodySide::Right => right_w += inf.weight,
                BodySide::Center => {}
            }
            if inf.weight > dom_w {
                dom_w = inf.weight;
                dom_side = side;
            }
        }
        let on_left = dom_side == BodySide::Left || left_w > 0.5;
        let on_right = dom_side == BodySide::Right || right_w > 0.5;
        if (on_left && right_w > opts.cross_limb_thresh)
            || (on_right && left_w > opts.cross_limb_thresh)
        {
            cross_limb_violations += 1;
        }
    }

    // 3. Quaternion continuity, track validity & loop seam angles.
    let mut quat_flips = 0usize;
    let mut max_loop_seam_deg = 0.0f32;
    for seq in anims {
        let is_loop = is_loop_sequence(&seq.name, opts.loop_sequences.as_ref());
        for tr in &seq.tracks {
            if tr.bone >= n_bones {
                record_invalid(format!(
                    "sequence `{}` references out-of-bounds bone {}",
                    seq.name, tr.bone
                ));
            }
            for &t in &tr.times {
                if !t.is_finite() {
                    record_invalid(format!(
                        "sequence `{}` bone {} has non-finite key time",
                        seq.name, tr.bone
                    ));
                    break;
                }
            }
            for &trans in &tr.translations {
                if !trans.iter().all(|x| x.is_finite()) {
                    can_eval_lbs = false;
                    record_invalid(format!(
                        "sequence `{}` bone {} has non-finite translation",
                        seq.name, tr.bone
                    ));
                    break;
                }
            }
            if tr.rotations.is_empty() {
                continue;
            }
            for &q in &tr.rotations {
                if !q.iter().all(|x| x.is_finite()) {
                    can_eval_lbs = false;
                    record_invalid(format!(
                        "sequence `{}` bone {} has non-finite quaternion",
                        seq.name, tr.bone
                    ));
                    break;
                }
                let norm = quat_dot(q, q).sqrt();
                if !norm.is_finite() || (norm - 1.0).abs() > 1e-2 {
                    record_invalid(format!(
                        "sequence `{}` bone {} has non-unit quaternion",
                        seq.name, tr.bone
                    ));
                    break;
                }
            }
            for pair in tr.rotations.windows(2) {
                if quat_dot(pair[0], pair[1]) < 0.0 {
                    quat_flips += 1;
                }
            }
            if is_loop && tr.rotations.len() >= 2 {
                let first = tr.rotations[0];
                let last = *tr.rotations.last().unwrap();
                let deg = quat_angle_deg(first, last);
                if deg.is_finite() {
                    max_loop_seam_deg = max_loop_seam_deg.max(deg);
                } else {
                    record_invalid(format!(
                        "sequence `{}` bone {} has non-finite loop seam angle",
                        seq.name, tr.bone
                    ));
                }
            }
        }
    }

    // 4. Deformation checks: bind pose FIRST, then animated frames (if present).
    let mut bind_max_edge_stretch = 1.0f32;
    let mut bind_flip_count = 0usize;
    let mut anim_p99_edge_stretch = 1.0f32;
    let mut anim_flipped_area_ratio = 0.0f32;
    let mut max_edge_stretch = 1.0f32;
    let mut flip_count = 0usize;

    if can_eval_lbs {
        let bind_g = eval_world_bind_transforms(&mesh.skeleton, conv);
        let (edges, bind_edge_lens, nonfinite_edges) = collect_bind_edges(mesh);
        for _ in 0..nonfinite_edges {
            record_invalid("mesh contains non-finite bind edge length".to_string());
        }
        let tris = collect_bind_tris(mesh);
        let total_bind_area: f64 = tris.iter().map(|t| t.bind_area as f64).sum();

        struct PoseStats {
            max_stretch: f32,
            p99_stretch: f32,
            flips: usize,
            flipped_area_ratio: f32,
        }

        let mut eval_pose = |pose_g: &[Transform3], label: &str| -> PoseStats {
            for (bi, &(rm, tm)) in pose_g.iter().enumerate() {
                let finite =
                    rm.iter().flatten().all(|x| x.is_finite()) && tm.iter().all(|x| x.is_finite());
                if !finite {
                    reflected_bone_count += 1;
                    record_invalid(format!("{label}: bone {bi} transform is non-finite"));
                    continue;
                }
                let det = mat3_det(&rm);
                if !det.is_finite() {
                    reflected_bone_count += 1;
                    record_invalid(format!("{label}: bone {bi} determinant is non-finite"));
                } else if det <= 0.0 {
                    reflected_bone_count += 1;
                }
            }

            let posed = eval_lbs_mesh(mesh, &bind_g, pose_g);
            for (vi, p) in posed.iter().enumerate() {
                if !p.iter().all(|x| x.is_finite()) {
                    record_invalid(format!("{label}: deformed vertex {vi} is non-finite"));
                    break;
                }
            }

            for group in &seam_groups {
                let p0 = posed[group[0]];
                for &wi in &group[1..] {
                    let d = vec3_dist(posed[wi], p0);
                    if d.is_finite() {
                        seam_tear_max_uu = seam_tear_max_uu.max(d);
                    } else {
                        record_invalid(format!("{label}: non-finite posed seam distance"));
                    }
                }
            }

            let mut max_stretch = 1.0f32;
            let mut stretches = Vec::with_capacity(edges.len());
            for (&(u, v), &d0) in edges.iter().zip(&bind_edge_lens) {
                let d1 = vec3_dist(posed[u], posed[v]);
                if !d1.is_finite() || !d0.is_finite() || d0 <= 0.0 {
                    record_invalid(format!("{label}: non-finite posed edge length"));
                    continue;
                }
                let ratio = d1 / d0;
                max_stretch = max_stretch.max(ratio);
                stretches.push(ratio);
            }
            let p99_stretch = if stretches.is_empty() {
                1.0
            } else {
                stretches.sort_by(|a, b| a.total_cmp(b));
                let idx = ((stretches.len() as f64 * 0.99) as usize).min(stretches.len() - 1);
                stretches[idx]
            };

            let mut flips = 0usize;
            let mut flipped_area = 0.0f64;
            for tri in &tris {
                let pa = posed[tri.indices[0]];
                let pb = posed[tri.indices[1]];
                let pc = posed[tri.indices[2]];
                let n_pose = vec3_cross(vec3_sub(pb, pa), vec3_sub(pc, pa));
                let flipped = match vec3_normalize(n_pose) {
                    None => true,
                    Some(u_pose) => {
                        let r_delta = if let Some(dom) = tri.dom_bone {
                            mat3_mul(&pose_g[dom].0, &mat3_transpose(&bind_g[dom].0))
                        } else {
                            crate::convert::vertex_to_skeletal::procrustes::MAT3_IDENTITY
                        };
                        let n_expected = vec3_normalize(mat3_mul_vec(&r_delta, tri.bind_normal))
                            .unwrap_or(tri.bind_normal);
                        vec3_dot(u_pose, n_expected) < -0.25
                    }
                };
                if flipped {
                    flips += 1;
                    flipped_area += tri.bind_area as f64;
                }
            }
            let flipped_area_ratio = if total_bind_area > 0.0 {
                (flipped_area / total_bind_area) as f32
            } else {
                0.0
            };

            PoseStats {
                max_stretch,
                p99_stretch,
                flips,
                flipped_area_ratio,
            }
        };

        // Always evaluate bind pose first.
        let bind_stats = eval_pose(&bind_g, "bind");
        bind_max_edge_stretch = bind_stats.max_stretch;
        bind_flip_count = bind_stats.flips;
        max_edge_stretch = bind_max_edge_stretch;
        flip_count = bind_flip_count;

        // Then evaluate sampled animation frames when animations are present.
        for seq in anims {
            let n_frames = seq.num_frames.max(1) as usize;
            let sample_indices = sampled_frame_indices(n_frames);
            for f in sample_indices {
                let pose_g = eval_world_frame_transforms(&mesh.skeleton, seq, f, conv);
                let label = format!("`{}` frame {f}", seq.name);
                let st = eval_pose(&pose_g, &label);
                anim_p99_edge_stretch = anim_p99_edge_stretch.max(st.p99_stretch);
                anim_flipped_area_ratio = anim_flipped_area_ratio.max(st.flipped_area_ratio);
                max_edge_stretch = max_edge_stretch.max(st.max_stretch);
                flip_count += st.flips;
            }
        }
    }

    // 5. Weapon barrel dot check.
    let mut weapon_ok = true;
    let barrel_dot = if let Some(want_dir) = opts.expected_barrel_dir.and_then(vec3_normalize) {
        if let Some(wb) = find_weapon_bone(mesh, opts.weapon_bone) {
            let idle = anims
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("Idle_Rifle"))
                .or_else(|| {
                    anims
                        .iter()
                        .find(|a| a.name.eq_ignore_ascii_case("Idle_Rest"))
                })
                .or_else(|| anims.first());
            let pose_g = match idle {
                Some(seq) => eval_world_frame_transforms(&mesh.skeleton, seq, 0, conv),
                None => eval_world_bind_transforms(&mesh.skeleton, conv),
            };
            let actual = pose_g
                .get(wb)
                .and_then(|(r, _)| vec3_normalize(mat3_mul_vec(r, [1.0, 0.0, 0.0])));
            match actual {
                Some(dir) => Some(vec3_dot(dir, want_dir).clamp(-1.0, 1.0)),
                None => {
                    notes.push("weapon bone rotation produced degenerate forward vector".into());
                    weapon_ok = false;
                    None
                }
            }
        } else {
            notes.push("expected_barrel_dir given but no weapon bone found".into());
            weapon_ok = false;
            None
        }
    } else {
        None
    };

    if seam_tear_max_uu > opts.max_seam_tear_uu {
        notes.push(format!(
            "seam_tear_max_uu {seam_tear_max_uu:.5} exceeds {:.5}",
            opts.max_seam_tear_uu
        ));
    }
    if bind_max_edge_stretch > opts.max_bind_edge_stretch {
        notes.push(format!(
            "bind_max_edge_stretch {bind_max_edge_stretch:.4} exceeds {:.4}",
            opts.max_bind_edge_stretch
        ));
    }
    if bind_flip_count > 0 {
        notes.push(format!(
            "{bind_flip_count} inverted/collapsed bind-pose triangle(s)"
        ));
    }
    if anim_p99_edge_stretch > opts.max_anim_p99_edge_stretch {
        notes.push(format!(
            "anim_p99_edge_stretch {anim_p99_edge_stretch:.3} exceeds {:.3}",
            opts.max_anim_p99_edge_stretch
        ));
    }
    if anim_flipped_area_ratio > opts.max_anim_flipped_area_ratio {
        notes.push(format!(
            "anim_flipped_area_ratio {:.4} exceeds {:.4}",
            anim_flipped_area_ratio, opts.max_anim_flipped_area_ratio
        ));
    }
    if reflected_bone_count > 0 {
        notes.push(format!(
            "{reflected_bone_count} reflected or non-finite bone transform(s)"
        ));
    }
    if cross_limb_violations > 0 {
        notes.push(format!(
            "{cross_limb_violations} vertex(es) with > {:.2} cross-limb weight",
            opts.cross_limb_thresh
        ));
    }
    if quat_flips > 0 {
        notes.push(format!("{quat_flips} quaternion sign flip(s)"));
    }
    if max_loop_seam_deg > opts.max_loop_seam_deg {
        notes.push(format!(
            "max_loop_seam_deg {max_loop_seam_deg:.2} exceeds {:.1}",
            opts.max_loop_seam_deg
        ));
    }
    if let Some(bd) = barrel_dot {
        if bd < opts.min_barrel_dot {
            notes.push(format!(
                "barrel_dot {bd:.3} below {:.2}",
                opts.min_barrel_dot
            ));
        }
    }

    let passed = invalid_data_count == 0
        && reflected_bone_count == 0
        && weapon_ok
        && bind_flip_count == 0
        && bind_max_edge_stretch <= opts.max_bind_edge_stretch
        && anim_p99_edge_stretch <= opts.max_anim_p99_edge_stretch
        && anim_flipped_area_ratio <= opts.max_anim_flipped_area_ratio
        && cross_limb_violations == 0
        && seam_tear_max_uu <= opts.max_seam_tear_uu
        && quat_flips == 0
        && max_loop_seam_deg <= opts.max_loop_seam_deg
        && barrel_dot.is_none_or(|d| d >= opts.min_barrel_dot);

    if passed {
        notes.push("all precision gates passed".to_string());
    }

    PrecisionPortReport {
        vertex_count,
        seam_group_count,
        seam_tear_max_uu,
        bind_max_edge_stretch,
        bind_flip_count,
        anim_p99_edge_stretch,
        anim_flipped_area_ratio,
        max_edge_stretch,
        flip_count,
        reflected_bone_count,
        invalid_data_count,
        cross_limb_violations,
        quat_flips,
        max_loop_seam_deg,
        barrel_dot,
        passed,
        notes,
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn collect_seam_groups(
    mesh: &IrSkeletalMesh,
    weld_eps: f32,
) -> crate::error::Result<Vec<Vec<usize>>> {
    if mesh.vertices.is_empty()
        || mesh
            .vertices
            .iter()
            .any(|v| !v.position.iter().all(|x| x.is_finite()))
    {
        return Ok(Vec::new());
    }
    Ok(build_bind_weld_groups(mesh, weld_eps)?
        .into_iter()
        .filter(|g| g.len() > 1)
        .collect())
}

fn collect_bind_edges(mesh: &IrSkeletalMesh) -> (Vec<(usize, usize)>, Vec<f32>, usize) {
    let n = mesh.vertices.len();
    let mut raw = Vec::new();
    for tri in mesh.indices.as_chunks::<3>().0 {
        let [a, b, c] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
        if a.max(b).max(c) >= n {
            continue;
        }
        for (u, v) in [(a, b), (b, c), (c, a)] {
            if u != v {
                raw.push(if u < v { (u, v) } else { (v, u) });
            }
        }
    }
    raw.sort_unstable();
    raw.dedup();
    let mut edges = Vec::new();
    let mut lens = Vec::new();
    let mut nonfinite = 0usize;
    for (u, v) in raw {
        let d = vec3_dist(mesh.vertices[u].position, mesh.vertices[v].position);
        if !d.is_finite() {
            nonfinite += 1;
            continue;
        }
        if d >= 0.25 {
            edges.push((u, v));
            lens.push(d);
        }
    }
    (edges, lens, nonfinite)
}

struct BindTri {
    indices: [usize; 3],
    bind_normal: [f32; 3],
    bind_area: f32,
    dom_bone: Option<usize>,
}

fn collect_bind_tris(mesh: &IrSkeletalMesh) -> Vec<BindTri> {
    let n = mesh.vertices.len();
    let n_bones = mesh.skeleton.bones.len();
    let mut out = Vec::new();
    for tri in mesh.indices.as_chunks::<3>().0 {
        let [a, b, c] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
        if a.max(b).max(c) >= n || a == b || b == c || c == a {
            continue;
        }
        let pa = mesh.vertices[a].position;
        let pb = mesh.vertices[b].position;
        let pc = mesh.vertices[c].position;
        let raw_n = vec3_cross(vec3_sub(pb, pa), vec3_sub(pc, pa));
        let bind_area = 0.5 * vec3_len(raw_n);
        if !bind_area.is_finite() || bind_area <= 0.0 {
            continue;
        }
        let Some(bind_normal) = vec3_normalize(raw_n) else {
            continue;
        };
        let mut bone_w: std::collections::HashMap<usize, f32> = std::collections::HashMap::new();
        for idx in [a, b, c] {
            for inf in &mesh.vertices[idx].influences {
                let bi = inf.bone as usize;
                if bi < n_bones && inf.weight > 0.0 && inf.weight.is_finite() {
                    *bone_w.entry(bi).or_insert(0.0) += inf.weight;
                }
            }
        }
        let dom_bone = bone_w
            .into_iter()
            .max_by(|x, y| x.1.total_cmp(&y.1).then_with(|| y.0.cmp(&x.0)))
            .map(|(bi, _)| bi);
        out.push(BindTri {
            indices: [a, b, c],
            bind_normal,
            bind_area,
            dom_bone,
        });
    }
    out
}

fn sampled_frame_indices(n_frames: usize) -> Vec<usize> {
    if n_frames <= 8 {
        return (0..n_frames).collect();
    }
    let step = (n_frames / 8).max(1);
    let mut out: Vec<usize> = (0..n_frames).step_by(step).collect();
    if out.last().copied() != Some(n_frames - 1) {
        out.push(n_frames - 1);
    }
    out
}

fn find_weapon_bone(mesh: &IrSkeletalMesh, explicit: Option<usize>) -> Option<usize> {
    if let Some(wb) = explicit {
        if wb < mesh.skeleton.bones.len() {
            return Some(wb);
        }
    }
    const CANDIDATES: &[&str] = &[
        "ut_righthand",
        "Bone_weapon",
        "b_RightWeapon",
        "weaponbone",
        "weapon",
    ];
    for &cand in CANDIDATES {
        if let Some(idx) = mesh
            .skeleton
            .bones
            .iter()
            .position(|b| b.name.eq_ignore_ascii_case(cand))
        {
            return Some(idx);
        }
    }
    None
}

fn is_loop_sequence(name: &str, custom: Option<&HashSet<String>>) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if let Some(set) = custom {
        return set.contains(&lower);
    }
    const DEFAULT_LOOPS: &[&str] = &[
        "idle_rest",
        "idle_rifle",
        "idle_biggun",
        "idle_character01",
        "idle_character02",
        "idle_character03",
        "idle_chat",
        "crouch",
        "runf",
        "runb",
        "runl",
        "runr",
        "walkf",
        "walkb",
        "walkl",
        "walkr",
        "crouchf",
        "crouchb",
        "crouchl",
        "crouchr",
        "swimf",
        "swimb",
        "swiml",
        "swimr",
        "swim_tread",
        "turnl",
        "turnr",
        "crouch_turnl",
        "crouch_turnr",
        "vehicle_driving",
    ];
    DEFAULT_LOOPS.contains(&lower.as_str())
        || lower.starts_with("run")
        || lower.starts_with("walk")
        || lower.starts_with("idle")
        || lower.starts_with("loop")
        || lower.starts_with("swim")
}
