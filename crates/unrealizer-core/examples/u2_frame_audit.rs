// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

//! Frame-by-frame Unrealizer audit across compiled UT2004 character
//! ports in a sandbox (`u2_frame_audit <sandbox> <out.json> [prefix]`).
//!
//! Checks mesh integrity (winding volume, textures, weapon socket) and
//! evaluates every frame of every UT2004 animation slot with `Rig::globals_at`
//! and `Rig::skin_pawn` for non-finite values, vertex explosions, bone
//! detachments, mid-clip quaternion snaps, floor drift, and weapon sockets.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Serialize;
use unrealizer_core::ir::IrAnimSequence;
use unrealizer_core::package::{ObjectRef, Package};
use unrealizer_core::ut2004_port::pose::{
    bounds, cross, dot, floor_z, len, qangle_deg, sub, Rig, V3,
};
use unrealizer_core::ut2004_port::{load_ue2_port_source, verify_skeletal_mesh_materials};

#[derive(Serialize)]
struct Anomaly {
    character: String,
    clip: String,
    frame: i32,
    kind: String,
    detail: String,
}

#[derive(Serialize)]
struct CharSummary {
    package: String,
    vertices: usize,
    triangles: usize,
    materials: usize,
    empty_texture_slots: usize,
    enclosed_volume_ratio: f32,
    has_ut_righthand: bool,
    ut_slots_checked: usize,
    total_frames_checked: usize,
    anomalies: usize,
    material_audit_clean: bool,
}

#[derive(Serialize)]
struct AuditReport {
    characters: usize,
    total_clips: usize,
    total_frames: usize,
    total_anomalies: usize,
    per_character: Vec<CharSummary>,
    anomalies: Vec<Anomaly>,
}

fn enclosed_volume_ratio(pts: &[V3], indices: &[u32]) -> f32 {
    if pts.is_empty() || indices.len() < 3 {
        return 0.0;
    }
    let (lo, hi) = bounds(pts);
    let box_vol = ((hi[0] - lo[0]) * (hi[1] - lo[1]) * (hi[2] - lo[2])).max(1e-3);
    let mut vol6 = 0.0f64;
    for t in indices.as_chunks::<3>().0 {
        let (a, b, c) = (pts[t[0] as usize], pts[t[1] as usize], pts[t[2] as usize]);
        let cr = cross(b, c);
        vol6 += dot(a, cr) as f64;
    }
    (vol6 / 6.0) as f32 / box_vol
}

fn is_smooth_loop(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with("idle")
        || n.starts_with("run")
        || n.starts_with("walk")
        || n.starts_with("crouch")
        || n.starts_with("swim")
        || n == "turnl"
        || n == "turnr"
}

fn is_grounded_loop(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "idle_rest"
        || n == "idle_rifle"
        || n == "idle_biggun"
        || n.starts_with("run")
        || n.starts_with("walk")
        || n == "crouch"
        || n.starts_with("crouchf")
        || n.starts_with("crouchb")
        || n.starts_with("crouchl")
        || n.starts_with("crouchr")
        || n == "turnl"
        || n == "turnr"
}

fn is_bound_loop(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "runf" | "runb" | "runl" | "runr" | "walkb"
    )
}

fn is_weapon_slot(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "idle_rifle"
            | "idle_biggun"
            | "rifle_aimed"
            | "rifle_burst"
            | "biggun_aimed"
            | "biggun_burst"
            | "crouch_aimed"
            | "crouch_burst"
            | "weapon_switch"
    )
}

fn load_stock_slot_names(sandbox: &Path) -> BTreeSet<String> {
    let stock_path = sandbox.join("Animations/HumanMaleA.ukx");
    let b = load_ue2_port_source(&stock_path, None, Some("MercMaleD"), None, true, &[])
        .expect("load stock HumanMaleA.ukx");
    b.closure
        .character
        .animations
        .iter()
        .map(|a| a.name.to_ascii_lowercase())
        .collect()
}

/// Donor sequences for a compiled `.u` whose mesh links to an animation
/// package: the `MeshAnimation` import's outer package, looked up as
/// `<sandbox>/Animations/<pkg>.ukx` (sandbox = parent of the `.u`'s folder).
fn load_linked_animations(pkg_path: &Path, pkg_bytes: &[u8]) -> Vec<IrAnimSequence> {
    let Ok(pkg) = Package::parse(pkg_bytes) else {
        return Vec::new();
    };
    let Some(anim_dir) = pkg_path
        .parent()
        .and_then(Path::parent)
        .map(|root| root.join("Animations"))
    else {
        return Vec::new();
    };
    for imp in &pkg.imports {
        if !imp.class_name.eq_ignore_ascii_case("MeshAnimation") {
            continue;
        }
        let ObjectRef::Import(outer) = imp.outer else {
            continue;
        };
        let Some(anim_pkg) = pkg.imports.get(outer as usize) else {
            continue;
        };
        let Some(ukx) = std::fs::read_dir(&anim_dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .find(|p| {
                p.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case(&anim_pkg.object_name))
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("ukx"))
            })
        else {
            continue;
        };
        for mesh in [
            None,
            (!imp.object_name.is_empty()).then_some(imp.object_name.as_str()),
            Some("MercMaleD"),
        ] {
            if let Ok(b) = load_ue2_port_source(&ukx, None, mesh, None, true, &[]) {
                if !b.closure.character.animations.is_empty() {
                    return b.closure.character.animations;
                }
            }
        }
    }
    Vec::new()
}

fn audit_character(
    pkg_path: &Path,
    pkg_name: &str,
    stock_slots: &BTreeSet<String>,
    anomalies: &mut Vec<Anomaly>,
) -> CharSummary {
    let mesh_name = format!("{pkg_name}Mesh");
    let bundle = load_ue2_port_source(pkg_path, None, Some(&mesh_name), None, true, &[])
        .unwrap_or_else(|e| panic!("failed to load {pkg_name}: {e}"));
    let pkg_bytes = std::fs::read(pkg_path).expect("read .u");
    let mat_clean = verify_skeletal_mesh_materials(&pkg_bytes)
        .map(|m| m.broken_meshes.is_empty())
        .unwrap_or(false);

    let ch = &bundle.closure.character;
    let rig = Rig::new(&ch.mesh);
    let bind_pts = rig.skin_pawn(&rig.bind_global, 1);
    let vol_ratio = enclosed_volume_ratio(&bind_pts, &ch.mesh.indices);
    let empty_tex = bundle
        .closure
        .textures
        .iter()
        .filter(|t| t.is_none())
        .count();
    let has_ut_righthand = ch
        .mesh
        .skeleton
        .bones
        .iter()
        .any(|b| b.name.eq_ignore_ascii_case("ut_righthand"));
    // Meshes linked to a stock animation set (`stock_anim_link`) carry no
    // sequences of their own; audit them against the real donor clips.
    let linked_anims = if ch.animations.is_empty() {
        load_linked_animations(pkg_path, &pkg_bytes)
    } else {
        Vec::new()
    };
    let own_anims: &[IrAnimSequence] = if ch.animations.is_empty() {
        &linked_anims
    } else {
        &ch.animations
    };

    let mut char_anom = 0usize;
    let mut push_anom = |clip: &str, frame: i32, kind: &str, detail: String| {
        char_anom += 1;
        anomalies.push(Anomaly {
            character: pkg_name.to_string(),
            clip: clip.to_string(),
            frame,
            kind: kind.to_string(),
            detail,
        });
    };

    if !mat_clean {
        push_anom(
            "<mesh>",
            -1,
            "material_audit",
            "FMeshMaterial routing not clean".into(),
        );
    }
    if empty_tex > 0 {
        push_anom(
            "<mesh>",
            -1,
            "missing_texture",
            format!("{empty_tex} empty texture slot(s)"),
        );
    }
    if !has_ut_righthand {
        push_anom(
            "<mesh>",
            -1,
            "missing_socket",
            "no ut_righthand bone".into(),
        );
    }
    if !vol_ratio.is_finite() || vol_ratio > 0.02 {
        push_anom(
            "<mesh>",
            -1,
            "winding",
            format!("enclosed volume ratio {vol_ratio:+.3} > 0.02"),
        );
    }

    let pelvis_idx = rig
        .bone("bip01 pelvis")
        .or_else(|| rig.bone("pelvis"))
        .unwrap_or(0);
    let bind_pelvis = rig.bone_pawn(&rig.bind_global, pelvis_idx);
    let bind_max_r = bind_pts
        .iter()
        .map(|&p| len(sub(p, bind_pelvis)))
        .fold(1.0f32, f32::max);

    let tracked_bones: Vec<(usize, usize, f32)> = rig
        .parents
        .iter()
        .enumerate()
        .filter_map(|(i, &p)| {
            if p < 0 {
                return None;
            }
            let n = ch.mesh.skeleton.bones[i].name.to_ascii_lowercase();
            let has_tok = n
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|t| matches!(t, "nub" | "end" | "tip" | "ring"));
            if n.starts_with("ut_")
                || n.starts_with("b_ik_")
                || n.contains("blades")
                || n.contains("weapon")
                || has_tok
                || p == 0
                || n.contains("hips")
                || n.contains("pelvis")
                || n.contains("finger")
                || n.contains("thumb")
                || n.contains("index")
                || n.contains("middle")
                || n.contains("pinky")
                || n.contains("toe")
            {
                return None;
            }
            let d = len(sub(
                rig.bone_pawn(&rig.bind_global, i),
                rig.bone_pawn(&rig.bind_global, p as usize),
            ));
            (d > 2.0).then_some((i, p as usize, d))
        })
        .collect();

    let idle_seq = own_anims
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("Idle_Rest"));
    let idle_floor = floor_z(&rig.skin_pawn(&rig.globals_at(idle_seq, 0.0), 1));
    if !idle_floor.is_finite() {
        push_anom(
            "Idle_Rest",
            0,
            "floor_drift",
            "non-finite Idle_Rest floor".into(),
        );
    }

    let socket_idx = rig.bone("ut_righthand");

    let mut checked_clips = 0usize;
    let mut checked_frames = 0usize;

    let mut clips_by_name: BTreeMap<String, &IrAnimSequence> = BTreeMap::new();
    for seq in own_anims {
        let lower = seq.name.to_ascii_lowercase();
        if stock_slots.contains(&lower) {
            clips_by_name.entry(seq.name.clone()).or_insert(seq);
        }
    }

    for slot in stock_slots {
        if !clips_by_name
            .keys()
            .any(|k| k.to_ascii_lowercase() == *slot)
        {
            push_anom(slot, -1, "missing_clip", "UT2004 slot missing".into());
        }
    }

    for (clip_name, seq) in clips_by_name {
        checked_clips += 1;
        let nf = seq.num_frames.max(1);
        let smooth = is_smooth_loop(&clip_name);
        let grounded = is_grounded_loop(&clip_name);
        let bound_loop = is_bound_loop(&clip_name);
        let weapon = is_weapon_slot(&clip_name);
        let mut prev_rots: Option<Vec<[f32; 4]>> = None;
        let mut logged_snap = false;
        let mut logged_detach = false;
        let mut logged_sink = false;
        let mut logged_floor = false;
        let mut logged_explode = false;
        let mut min_clip_fz = f32::INFINITY;
        let mut max_clip_fz = f32::NEG_INFINITY;

        for f in 0..nf {
            checked_frames += 1;
            let g = rig.globals_at(Some(seq), f as f32);
            let pts = rig.skin_pawn(&g, 1);

            if pts
                .iter()
                .any(|p| !(p[0].is_finite() && p[1].is_finite() && p[2].is_finite()))
            {
                push_anom(
                    &clip_name,
                    f,
                    "non_finite",
                    "non-finite skinned vertex".into(),
                );
                break;
            }

            let pel = rig.bone_pawn(&g, pelvis_idx);
            let max_r = pts.iter().map(|&p| len(sub(p, pel))).fold(0.0f32, f32::max);
            if !logged_explode && max_r > bind_max_r * 2.0 {
                logged_explode = true;
                push_anom(
                    &clip_name,
                    f,
                    "vertex_explosion",
                    format!("radius {max_r:.1} > 2x bind {bind_max_r:.1}"),
                );
            }

            if !logged_detach {
                for &(b, p, bind_d) in &tracked_bones {
                    let d = len(sub(rig.bone_pawn(&g, b), rig.bone_pawn(&g, p)));
                    let diff = (d - bind_d).abs();
                    if diff > 4.0 && diff / bind_d > 0.15 {
                        logged_detach = true;
                        push_anom(
                            &clip_name,
                            f,
                            "bone_detach",
                            format!(
                                "{} length {d:.2} vs bind {bind_d:.2}",
                                ch.mesh.skeleton.bones[b].name
                            ),
                        );
                        break;
                    }
                }
            }

            if grounded {
                let fz = floor_z(&pts);
                min_clip_fz = min_clip_fz.min(fz);
                max_clip_fz = max_clip_fz.max(fz);
                if !logged_sink && fz < idle_floor - 6.0 {
                    logged_sink = true;
                    push_anom(
                        &clip_name,
                        f,
                        "floor_sink",
                        format!("floor {fz:.2} < Idle_Rest {idle_floor:.2} - 6"),
                    );
                }
                if !bound_loop && !logged_floor && fz > idle_floor + 8.0 {
                    logged_floor = true;
                    push_anom(
                        &clip_name,
                        f,
                        "floor_drift",
                        format!("floor {fz:.2} vs Idle_Rest {idle_floor:.2}"),
                    );
                }
            }

            if weapon {
                if let Some(si) = socket_idx {
                    let sp = rig.bone_pawn(&g, si);
                    if !(sp[0].is_finite() && sp[1].is_finite() && sp[2].is_finite()) {
                        push_anom(
                            &clip_name,
                            f,
                            "bad_socket",
                            "non-finite weapon socket".into(),
                        );
                    }
                }
            }

            if smooth && nf > 2 {
                let rots: Vec<[f32; 4]> = (0..ch.mesh.skeleton.bones.len())
                    .map(|b| rig.bone_rot_pawn(&g, b))
                    .collect();
                if let Some(prev) = &prev_rots {
                    if !logged_snap {
                        for (b, (&r0, &r1)) in prev.iter().zip(rots.iter()).enumerate() {
                            let bn = ch.mesh.skeleton.bones[b].name.to_ascii_lowercase();
                            if bn.starts_with("ut_") || bn.contains("weapon") {
                                continue;
                            }
                            let ang = qangle_deg(r0, r1);
                            if !ang.is_finite() || ang > 110.0 {
                                logged_snap = true;
                                push_anom(
                                    &clip_name,
                                    f,
                                    "quat_snap",
                                    format!(
                                        "{} jumped {ang:.1} deg in 1 frame",
                                        ch.mesh.skeleton.bones[b].name
                                    ),
                                );
                                break;
                            }
                        }
                    }
                }
                prev_rots = Some(rots);
            }
        }
        if grounded
            && bound_loop
            && min_clip_fz.is_finite()
            && (min_clip_fz > idle_floor + 5.0 || max_clip_fz > idle_floor + 32.0)
        {
            push_anom(
                &clip_name,
                0,
                "floor_drift",
                format!(
                    "bound min={min_clip_fz:.2} max={max_clip_fz:.2} vs Idle_Rest {idle_floor:.2}"
                ),
            );
        }
    }

    CharSummary {
        package: pkg_name.to_string(),
        vertices: ch.mesh.vertices.len(),
        triangles: ch.mesh.indices.len() / 3,
        materials: ch.mesh.materials.len(),
        empty_texture_slots: empty_tex,
        enclosed_volume_ratio: vol_ratio,
        has_ut_righthand,
        ut_slots_checked: checked_clips,
        total_frames_checked: checked_frames,
        anomalies: char_anom,
        material_audit_clean: mat_clean,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let sandbox = PathBuf::from(
        args.get(1)
            .expect("usage: u2_frame_audit <sandbox> <out.json> [prefix]"),
    );
    let out_json = PathBuf::from(
        args.get(2)
            .expect("usage: u2_frame_audit <sandbox> <out.json> [prefix]"),
    );
    let prefix = args.get(3).map(|s| s.as_str()).unwrap_or("U2");

    let stock_slots = load_stock_slot_names(&sandbox);
    let mut pkgs: Vec<(String, PathBuf)> = std::fs::read_dir(sandbox.join("System"))
        .expect("read System dir")
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            let name = p.file_stem()?.to_str()?.to_string();
            let ext = p.extension()?.to_str()?;
            let prefix_ok = if prefix == "*" {
                true
            } else {
                name.starts_with(prefix)
            };
            (ext.eq_ignore_ascii_case("u") && prefix_ok && name.ends_with("SB"))
                .then_some((name, p))
        })
        .collect();
    pkgs.sort_by(|a, b| a.0.cmp(&b.0));
    if pkgs.is_empty() {
        eprintln!(
            "no {prefix}*SB.u packages found in {}/System",
            sandbox.display()
        );
        std::process::exit(1);
    }

    let mut per_character = Vec::new();
    let mut anomalies = Vec::new();
    let mut total_clips = 0usize;
    let mut total_frames = 0usize;

    for (name, path) in &pkgs {
        let s = audit_character(path, name, &stock_slots, &mut anomalies);
        println!(
            "{:22} verts={:4} tris={:4} mats={} empty_tex={} vol={:+.3} clips={} frames={} anomalies={}",
            s.package,
            s.vertices,
            s.triangles,
            s.materials,
            s.empty_texture_slots,
            s.enclosed_volume_ratio,
            s.ut_slots_checked,
            s.total_frames_checked,
            s.anomalies
        );
        total_clips += s.ut_slots_checked;
        total_frames += s.total_frames_checked;
        per_character.push(s);
    }

    let report = AuditReport {
        characters: per_character.len(),
        total_clips,
        total_frames,
        total_anomalies: anomalies.len(),
        per_character,
        anomalies,
    };
    if let Some(parent) = out_json.parent() {
        std::fs::create_dir_all(parent).expect("create audit output dir");
    }
    std::fs::write(&out_json, serde_json::to_string_pretty(&report).unwrap()).expect("write json");
    println!(
        "AUDIT_DONE chars={} clips={} frames={} anomalies={}",
        report.characters, report.total_clips, report.total_frames, report.total_anomalies
    );
    for a in &report.anomalies {
        println!(
            "  ANOMALY {} {} f={} [{}]: {}",
            a.character, a.clip, a.frame, a.kind, a.detail
        );
    }
    let has_critical = report.anomalies.iter().any(|a| {
        matches!(
            a.kind.as_str(),
            "non_finite"
                | "vertex_explosion"
                | "bad_socket"
                | "missing_clip"
                | "material_audit"
                | "missing_texture"
                | "missing_socket"
        )
    });
    if has_critical {
        std::process::exit(1);
    }
}
