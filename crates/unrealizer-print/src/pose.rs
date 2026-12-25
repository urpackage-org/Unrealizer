// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Load a glTF (any Unrealizer conversion or mixer output) and bake one pose
//! into plain triangles: skinning, morph targets and node animation are all
//! evaluated at the chosen animation time.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::{anyhow, bail, Context};
use glam::{Mat4, Quat, Vec3};
use gltf::animation::util::ReadOutputs;
use gltf::animation::{Interpolation, Property};

use crate::model::{Image, Material, Mesh, Model};

/// Which pose to bake.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pose {
    /// Animation name (case-insensitive) or index; `None` = bind/rest pose.
    pub animation: Option<String>,
    /// Keyframe number within the animation (0-based). Wins over `time`.
    pub frame: Option<usize>,
    /// Time in seconds within the animation.
    pub time: Option<f32>,
}

/// Animation names and keyframe counts, for pose pickers.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct AnimationInfo {
    pub name: String,
    pub frames: usize,
    pub duration: f32,
}

/// List a glTF's animations without baking anything.
pub fn list_animations(path: &Path) -> anyhow::Result<Vec<AnimationInfo>> {
    let (doc, buffers, _) =
        gltf::import(path).with_context(|| format!("failed to import {}", path.display()))?;
    let mut out: Vec<AnimationInfo> = doc
        .animations()
        .map(|a| {
            let times = key_times(&a, &buffers);
            AnimationInfo {
                name: anim_name(&a),
                frames: times.len(),
                duration: times.last().copied().unwrap_or(0.0),
            }
        })
        .collect();
    if out.is_empty() {
        let frames = doc
            .meshes()
            .flat_map(|m| {
                m.primitives()
                    .map(|p| p.morph_targets().len())
                    .collect::<Vec<_>>()
            })
            .max()
            .unwrap_or(0);
        if frames > 0 {
            // Pose these with a frame number and no animation name.
            out.push(AnimationInfo {
                name: String::new(),
                frames: frames + 1,
                duration: 0.0,
            });
        }
    }
    Ok(out)
}

fn anim_name(a: &gltf::Animation) -> String {
    a.name()
        .map(String::from)
        .unwrap_or_else(|| format!("Anim {}", a.index()))
}

/// The longest keyframe time list of an animation (its "frames").
fn key_times(a: &gltf::Animation, buffers: &[gltf::buffer::Data]) -> Vec<f32> {
    let mut best: Vec<f32> = Vec::new();
    for ch in a.channels() {
        let reader = ch.reader(|b| buffers.get(b.index()).map(|d| &d.0[..]));
        if let Some(inputs) = reader.read_inputs() {
            let t: Vec<f32> = inputs.collect();
            if t.len() > best.len() {
                best = t;
            }
        }
    }
    best
}

/// glTF (Y-up, metres) → print space (Z-up, millimetres). A proper rotation,
/// so triangle winding is preserved.
pub fn gltf_to_print(p: Vec3) -> Vec3 {
    Vec3::new(p.x, -p.z, p.y) * 1000.0
}

#[derive(Clone, Copy)]
struct Trs {
    t: Vec3,
    r: Quat,
    s: Vec3,
}

impl Trs {
    fn matrix(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.s, self.r, self.t)
    }
}

/// Load `path` and bake `pose` into a [`Model`] in print space.
pub fn load_posed(path: &Path, pose: &Pose) -> anyhow::Result<Model> {
    if pose.time.is_some_and(|t| !t.is_finite()) {
        bail!("--time must be finite");
    }
    let (doc, buffers, images) =
        gltf::import(path).with_context(|| format!("failed to import {}", path.display()))?;
    let get = |b: gltf::Buffer| buffers.get(b.index()).map(|d| &d.0[..]);

    // --- materials -------------------------------------------------------
    let images: Vec<Option<Arc<Image>>> = images.into_iter().map(to_rgba).collect();
    let mut materials: Vec<Material> = doc
        .materials()
        .enumerate()
        .map(|(i, m)| {
            let pbr = m.pbr_metallic_roughness();
            Material {
                name: m
                    .name()
                    .map(String::from)
                    .unwrap_or_else(|| format!("Material {i}")),
                color: pbr.base_color_factor(),
                texture: pbr
                    .base_color_texture()
                    .and_then(|t| images.get(t.texture().source().index()).cloned().flatten()),
            }
        })
        .collect();
    let default_material = materials.len() as u32;
    let mut used_default = false;

    // --- pose: node TRS, overridden by the chosen animation ---------------
    let mut trs: Vec<Trs> = doc
        .nodes()
        .map(|n| {
            let (t, r, s) = n.transform().decomposed();
            Trs {
                t: Vec3::from(t),
                r: Quat::from_array(r),
                s: Vec3::from(s),
            }
        })
        .collect();
    let mut morph_weights: HashMap<usize, Vec<f32>> = HashMap::new();

    if let Some(wanted) = &pose.animation {
        let anim = doc
            .animations()
            .find(|a| anim_name(a).eq_ignore_ascii_case(wanted))
            .or_else(|| {
                wanted
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| doc.animations().nth(i))
            })
            .ok_or_else(|| {
                let names: Vec<String> = doc.animations().map(|a| anim_name(&a)).collect();
                if names.is_empty() {
                    anyhow!("this model has no animations; leave the pose empty for the rest pose")
                } else {
                    anyhow!(
                        "no animation named `{wanted}`; available: {}",
                        names.join(", ")
                    )
                }
            })?;
        let times = key_times(&anim, &buffers);
        let t = match (pose.frame, pose.time) {
            (Some(f), _) => {
                if times.is_empty() {
                    0.0
                } else {
                    times[f.min(times.len() - 1)]
                }
            }
            (None, Some(t)) => t,
            (None, None) => times.first().copied().unwrap_or(0.0),
        };
        for ch in anim.channels() {
            let node = ch.target().node().index();
            let reader = ch.reader(get);
            let Some(inputs) = reader.read_inputs() else {
                continue;
            };
            let inputs: Vec<f32> = inputs.collect();
            let Some(outputs) = reader.read_outputs() else {
                continue;
            };
            let interp = ch.sampler().interpolation();
            match (ch.target().property(), outputs) {
                (Property::Translation, ReadOutputs::Translations(it)) => {
                    let v: Vec<Vec3> = it.map(Vec3::from).collect();
                    if let Some(x) = sample(&inputs, &v, t, interp, |a, b, f| a.lerp(b, f)) {
                        trs[node].t = x;
                    }
                }
                (Property::Scale, ReadOutputs::Scales(it)) => {
                    let v: Vec<Vec3> = it.map(Vec3::from).collect();
                    if let Some(x) = sample(&inputs, &v, t, interp, |a, b, f| a.lerp(b, f)) {
                        trs[node].s = x;
                    }
                }
                (Property::Rotation, ReadOutputs::Rotations(it)) => {
                    let v: Vec<Quat> = it.into_f32().map(Quat::from_array).collect();
                    if let Some(x) = sample(&inputs, &v, t, interp, |a, b, f| a.slerp(b, f)) {
                        trs[node].r = x.normalize();
                    }
                }
                (Property::MorphTargetWeights, ReadOutputs::MorphTargetWeights(it)) => {
                    let flat: Vec<f32> = it.into_f32().collect();
                    let sets = if interp == Interpolation::CubicSpline {
                        3
                    } else {
                        1
                    };
                    let n = flat.len() / inputs.len().max(1) / sets;
                    if n == 0 {
                        continue;
                    }
                    let mut track = Vec::with_capacity(inputs.len() * sets);
                    let weights: Option<Vec<_>> = (0..n)
                        .map(|target| {
                            track.clear();
                            track.extend(flat.iter().skip(target).step_by(n).copied());
                            sample(&inputs, &track, t, interp, |a, b, f| a + (b - a) * f)
                        })
                        .collect();
                    if let Some(w) = weights {
                        morph_weights.insert(node, w);
                    }
                }
                _ => {}
            }
        }
    }

    // Vertex-animated meshes without named sequences (UE1 `.3d`): a bare
    // frame number picks that morph frame.
    if pose.animation.is_none() {
        if (pose.frame.is_some() || pose.time.is_some())
            && doc.animations().len() > 0
            && !doc
                .meshes()
                .any(|m| m.primitives().any(|p| p.morph_targets().len() > 0))
        {
            let names: Vec<_> = doc.animations().map(|a| anim_name(&a)).collect();
            bail!(
                "choose --anim for --frame or --time. Available animations: {}",
                names.join(", ")
            );
        }
        if let Some(f) = pose.frame {
            for node in doc.nodes() {
                let Some(m) = node.mesh() else { continue };
                let targets = m
                    .primitives()
                    .map(|p| p.morph_targets().len())
                    .max()
                    .unwrap_or(0);
                if targets > 0 {
                    let mut w = vec![0.0; targets];
                    if f > 0 {
                        w[(f - 1).min(targets - 1)] = 1.0;
                    }
                    morph_weights.insert(node.index(), w);
                }
            }
        }
    }

    // --- world matrices ---------------------------------------------------
    let mut world = vec![Mat4::IDENTITY; doc.nodes().len()];
    let scene = doc
        .default_scene()
        .or_else(|| doc.scenes().next())
        .ok_or_else(|| anyhow!("glTF has no scene"))?;
    let mut in_scene = vec![false; world.len()];
    let mut stack: Vec<(gltf::Node, Mat4)> = scene.nodes().map(|n| (n, Mat4::IDENTITY)).collect();
    while let Some((node, parent)) = stack.pop() {
        if in_scene[node.index()] {
            bail!(
                "invalid glTF hierarchy: node {} appears twice",
                node.index()
            );
        }
        let m = parent * trs[node.index()].matrix();
        world[node.index()] = m;
        in_scene[node.index()] = true;
        for c in node.children() {
            stack.push((c, m));
        }
    }

    // --- bake geometry ----------------------------------------------------
    let mesh_names: std::collections::HashSet<_> = doc
        .nodes()
        .filter(|n| in_scene[n.index()])
        .filter_map(|n| Some(n.mesh()?.name()?.to_ascii_lowercase()))
        .collect();
    let mut mesh = Mesh::default();
    let mut any_uv = false;
    for node in doc.nodes() {
        let Some(gmesh) = node.mesh() else { continue };
        if !in_scene[node.index()] {
            continue;
        }
        // Unrealizer exports collision hulls alongside the render mesh.
        if let Some((name, number)) = gmesh
            .name()
            .and_then(|s| s.strip_prefix("UCX_"))
            .and_then(|s| s.rsplit_once('_'))
        {
            if number.len() >= 2
                && number.bytes().all(|c| c.is_ascii_digit())
                && mesh_names.contains(&name.to_ascii_lowercase())
            {
                continue;
            }
        }
        let joint_mats: Option<Vec<Mat4>> = node.skin().map(|skin| {
            let ibms: Vec<Mat4> = skin
                .reader(get)
                .read_inverse_bind_matrices()
                .map(|it| it.map(|m| Mat4::from_cols_array_2d(&m)).collect())
                .unwrap_or_default();
            skin.joints()
                .enumerate()
                .map(|(i, j)| world[j.index()] * ibms.get(i).copied().unwrap_or(Mat4::IDENTITY))
                .collect()
        });
        let node_world = world[node.index()];
        let weights: Vec<f32> = morph_weights
            .get(&node.index())
            .cloned()
            .or_else(|| node.weights().map(|w| w.to_vec()))
            .or_else(|| gmesh.weights().map(|w| w.to_vec()))
            .unwrap_or_default();

        for prim in gmesh.primitives() {
            use gltf::mesh::Mode;
            let step = match prim.mode() {
                Mode::Triangles => 3,
                Mode::TriangleStrip | Mode::TriangleFan => 1,
                _ => continue,
            };
            let reader = prim.reader(get);
            let Some(pos) = reader.read_positions() else {
                continue;
            };
            let mut pos: Vec<Vec3> = pos.map(Vec3::from).collect();
            // Morph targets.
            for (ti, (target_pos, _, _)) in reader.read_morph_targets().enumerate() {
                let w = weights.get(ti).copied().unwrap_or(0.0);
                if w == 0.0 {
                    continue;
                }
                if let Some(d) = target_pos {
                    for (p, d) in pos.iter_mut().zip(d) {
                        *p += Vec3::from(d) * w;
                    }
                }
            }
            // Skinning or rigid transform.
            let mut sets: Vec<_> = prim
                .attributes()
                .filter_map(|(attr, _)| {
                    let gltf::Semantic::Joints(i) = attr else {
                        return None;
                    };
                    Some(
                        reader
                            .read_joints(i)?
                            .into_u16()
                            .zip(reader.read_weights(i)?.into_f32()),
                    )
                })
                .collect();
            for p in &mut pos {
                let mut m = Mat4::ZERO;
                let mut total = 0.0;
                if let Some(jm) = &joint_mats {
                    for (j, w) in sets.iter_mut().filter_map(|set| set.next()) {
                        for k in 0..4 {
                            if w[k] > 0.0 {
                                if let Some(jmat) = jm.get(j[k] as usize) {
                                    m += *jmat * w[k];
                                    total += w[k];
                                }
                            }
                        }
                    }
                }
                *p = if total > 0.0 {
                    (m * (1.0 / total)).transform_point3(*p)
                } else {
                    node_world.transform_point3(*p)
                };
            }
            let mirrored = joint_mats.is_none() && node_world.determinant() < 0.0;

            let uv_set = prim
                .material()
                .pbr_metallic_roughness()
                .base_color_texture()
                .map_or(0, |t| t.tex_coord());
            let uvs: Option<Vec<[f32; 2]>> = reader
                .read_tex_coords(uv_set)
                .map(|t| t.into_f32().collect());
            let indices: Vec<u32> = match reader.read_indices() {
                Some(i) => i.into_u32().collect(),
                None => (0..pos.len() as u32).collect(),
            };
            let material = prim
                .material()
                .index()
                .map(|i| i as u32)
                .unwrap_or_else(|| {
                    used_default = true;
                    default_material
                });
            let base = mesh.positions.len() as u32;
            mesh.positions.extend(pos.iter().map(|p| gltf_to_print(*p)));
            any_uv |= uvs.is_some();
            for i in (2..indices.len()).step_by(step) {
                let mut tri = [indices[i - 2], indices[i - 1], indices[i]];
                match prim.mode() {
                    Mode::TriangleStrip if i % 2 == 1 => tri.swap(0, 1),
                    Mode::TriangleFan => tri[0] = indices[0],
                    _ => {}
                }
                if tri.iter().any(|&i| i as usize >= pos.len()) {
                    continue;
                }
                if mirrored {
                    tri.swap(1, 2);
                }
                mesh.triangles.push(tri.map(|i| i + base));
                mesh.material.push(material);
                let uv = |i: u32| {
                    uvs.as_ref()
                        .and_then(|u| u.get(i as usize).copied())
                        .unwrap_or([0.0, 0.0])
                };
                mesh.uvs.push([uv(tri[0]), uv(tri[1]), uv(tri[2])]);
            }
        }
    }
    if !any_uv {
        mesh.uvs.clear();
    }
    if used_default {
        materials.push(Material::solid("Default", [0.8, 0.8, 0.8, 1.0]));
    }
    if mesh.triangles.is_empty() {
        bail!("{} has no triangle meshes", path.display());
    }
    Ok(Model {
        name: path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "model".into()),
        mesh,
        materials,
    })
}

/// Sample a keyframed track at `t` (clamped to the track's range).
fn sample<T: Copy + std::ops::Add<Output = T> + std::ops::Mul<f32, Output = T>>(
    times: &[f32],
    values: &[T],
    t: f32,
    interp: Interpolation,
    lerp: impl Fn(T, T, f32) -> T,
) -> Option<T> {
    if times.is_empty() || !t.is_finite() {
        return None;
    }
    // Cubic splines store (in-tangent, value, out-tangent) per key.
    let value = |i: usize| -> Option<T> {
        match interp {
            Interpolation::CubicSpline => values.get(i * 3 + 1).cloned(),
            _ => values.get(i).cloned(),
        }
    };
    if times.len() == 1 || t <= times[0] {
        return value(0);
    }
    let last = times.len() - 1;
    if t >= times[last] {
        return value(last);
    }
    let i = times.partition_point(|&k| k <= t).saturating_sub(1);
    let (t0, t1) = (times[i], times[i + 1]);
    let f = if t1 > t0 { (t - t0) / (t1 - t0) } else { 0.0 };
    match interp {
        Interpolation::Step => value(i),
        Interpolation::CubicSpline => {
            let outgoing = *values.get(i * 3 + 2)?;
            let incoming = *values.get(i * 3 + 3)?;
            let f2 = f * f;
            let f3 = f2 * f;
            let dt = t1 - t0;
            Some(
                value(i)? * (2.0 * f3 - 3.0 * f2 + 1.0)
                    + outgoing * ((f3 - 2.0 * f2 + f) * dt)
                    + value(i + 1)? * (3.0 * f2 - 2.0 * f3)
                    + incoming * ((f3 - f2) * dt),
            )
        }
        Interpolation::Linear => Some(lerp(value(i)?, value(i + 1)?, f)),
    }
}

fn to_rgba(img: gltf::image::Data) -> Option<Arc<Image>> {
    use gltf::image::Format;
    let n = (img.width * img.height) as usize;
    let rgba: Vec<u8> = match img.format {
        Format::R8G8B8A8 => img.pixels,
        Format::R8G8B8 => img
            .pixels
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        Format::R8G8 => img
            .pixels
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        Format::R8 => img.pixels.iter().flat_map(|&p| [p, p, p, 255]).collect(),
        _ => return None,
    };
    (rgba.len() == n * 4).then(|| {
        Arc::new(Image {
            width: img.width,
            height: img.height,
            rgba,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::{json, Value};

    fn accessor(doc: &mut Value, bytes: &mut Vec<u8>, kind: &str, data: &[f32]) -> usize {
        let n = match kind {
            "VEC4" => 4,
            "VEC3" => 3,
            "VEC2" => 2,
            _ => 1,
        };
        let i = doc["accessors"].as_array().unwrap().len();
        doc["bufferViews"].as_array_mut().unwrap().push(json!({
            "buffer":0, "byteOffset":bytes.len(), "byteLength":data.len()*4
        }));
        doc["accessors"].as_array_mut().unwrap().push(json!({
            "bufferView":i, "componentType":5126, "count":data.len()/n, "type":kind
        }));
        bytes.extend(data.iter().flat_map(|x| x.to_le_bytes()));
        i
    }

    fn scene(edit: impl FnOnce(&mut Value, &mut Vec<u8>, &Path), check: impl FnOnce(&Path)) {
        let dir = crate::work_dir().unwrap();
        let mut doc = json!({
            "asset":{"version":"2.0"}, "scenes":[{"nodes":[0]}], "nodes":[{"mesh":0}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}],
            "bufferViews":[], "accessors":[]
        });
        let mut bytes = Vec::new();
        accessor(
            &mut doc,
            &mut bytes,
            "VEC3",
            &[0., 0., 0., 1., 0., 0., 0., 1., 0.],
        );
        doc["accessors"][0]["min"] = json!([0, 0, 0]);
        doc["accessors"][0]["max"] = json!([1, 1, 0]);
        edit(&mut doc, &mut bytes, &dir);
        doc["buffers"] = json!([{"uri":"mesh.bin","byteLength":bytes.len()}]);
        let path = dir.join("mesh.gltf");
        std::fs::write(dir.join("mesh.bin"), bytes).unwrap();
        std::fs::write(&path, doc.to_string()).unwrap();
        check(&path);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn morph(doc: &mut Value, bytes: &mut Vec<u8>, _: &Path) {
        let delta = accessor(doc, bytes, "VEC3", &[1., 0., 0., 1., 0., 0., 1., 0., 0.]);
        doc["meshes"][0]["primitives"][0]["targets"] = json!([{"POSITION":delta}]);
        doc["meshes"][0]["weights"] = json!([0.0]);
    }

    #[test]
    fn bare_frames_start_with_the_base_mesh() {
        scene(morph, |path| {
            assert_eq!(list_animations(path).unwrap()[0].frames, 2);
            for frame in 0..2 {
                let pose = Pose {
                    frame: Some(frame),
                    ..Default::default()
                };
                assert_eq!(
                    load_posed(path, &pose).unwrap().mesh.positions[0].x,
                    frame as f32 * 1000.0
                );
            }
        });
    }

    #[test]
    fn rest_pose_uses_node_weights() {
        scene(
            |d, b, p| {
                morph(d, b, p);
                d["nodes"] = json!([{"mesh":0},{"mesh":0,"weights":[1.0]}]);
                d["scenes"][0]["nodes"] = json!([0, 1]);
            },
            |path| {
                let m = load_posed(path, &Pose::default()).unwrap().mesh;
                assert_eq!((m.positions[0].x, m.positions[3].x), (0., 1000.));
            },
        );
    }

    fn animation(doc: &mut Value, bytes: &mut Vec<u8>, path: &str, kind: &str, keys: &[f32]) {
        let input = accessor(doc, bytes, "SCALAR", &[0., 1.]);
        let output = accessor(doc, bytes, kind, keys);
        doc["animations"] = json!([{"name":"Hold",
            "samplers":[{"input":input,"output":output,"interpolation":"CUBICSPLINE"}],
            "channels":[{"sampler":0,"target":{"node":0,"path":path}}]
        }]);
    }

    #[test]
    fn cubic_morph_keys_have_three_sets() {
        scene(
            |d, b, p| {
                morph(d, b, p);
                animation(d, b, "weights", "SCALAR", &[0., 0., 0., 0., 1., 0.]);
            },
            |path| {
                let pose = Pose {
                    animation: Some("Hold".into()),
                    time: Some(0.5),
                    frame: None,
                };
                assert_eq!(load_posed(path, &pose).unwrap().mesh.positions[0].x, 500.);
            },
        );
    }

    #[test]
    fn named_tracks_need_an_animation_selection() {
        scene(
            |d, b, _| animation(d, b, "translation", "VEC3", &[0.; 18]),
            |path| {
                for pose in [
                    Pose {
                        frame: Some(0),
                        ..Default::default()
                    },
                    Pose {
                        time: Some(0.),
                        ..Default::default()
                    },
                ] {
                    let err = load_posed(path, &pose).unwrap_err().to_string();
                    assert!(err.contains("--anim") && err.contains("Hold"));
                }
            },
        );
    }

    #[test]
    fn cubic_tracks_use_tangents_and_key_duration() {
        let sample_x = |dt, out, incoming| {
            sample(
                &[0., dt],
                &[0., 1., out, incoming, 2., 0.],
                dt * 0.25,
                Interpolation::CubicSpline,
                |a, b, f| a + (b - a) * f,
            )
            .unwrap()
        };
        assert_eq!(sample_x(1., 0., 0.), 1.15625);
        assert_eq!(sample_x(2., 1., 1.), 1.34375);
    }

    #[test]
    fn non_finite_time_is_rejected() {
        assert_eq!(
            sample(&[0.], &[1.], f32::NAN, Interpolation::Linear, |a, _, _| a),
            None
        );
        scene(
            |_, _, _| {},
            |path| {
                let pose = Pose {
                    time: Some(f32::NAN),
                    ..Default::default()
                };
                assert!(load_posed(path, &pose)
                    .unwrap_err()
                    .to_string()
                    .contains("--time"));
            },
        );
    }

    #[test]
    fn scene_cycles_are_rejected() {
        for nodes in [
            json!([{"children":[0]}]),
            json!([{"children":[1]},{"children":[0]}]),
        ] {
            scene(
                |d, _, _| d["nodes"] = nodes,
                |path| {
                    let err = load_posed(path, &Pose::default()).unwrap_err();
                    assert!(err.to_string().contains("hierarchy"));
                },
            );
        }
    }

    #[test]
    fn only_paired_collision_hulls_are_excluded() {
        scene(
            |d, _, _| {
                let primitive = d["meshes"][0]["primitives"].clone();
                d["meshes"] = json!([
                    {"name":"Rail","primitives":primitive},
                    {"name":"UCX_Rail_00","primitives":primitive},
                    {"name":"UCX_Orphan_00","primitives":primitive}
                ]);
                d["nodes"] = json!([{"mesh":0},{"mesh":1,"scale":[3,3,3]},{"mesh":2}]);
                d["scenes"][0]["nodes"] = json!([0, 1, 2]);
            },
            |path| {
                let m = load_posed(path, &Pose::default()).unwrap().mesh;
                assert_eq!(m.triangles.len(), 2);
                assert_eq!(m.bounds().unwrap().1.x, 1000.);
            },
        );
    }

    #[test]
    fn strips_and_fans_keep_winding() {
        for (mode, last) in [(5, [5, 4, 6]), (6, [3, 5, 6])] {
            scene(
                |d, b, _| {
                    let i = accessor(
                        d,
                        b,
                        "VEC3",
                        &[0., 0., 0., 1., 0., 0., 0., 1., 0., 1., 1., 0.],
                    );
                    d["accessors"][i]["min"] = json!([0, 0, 0]);
                    d["accessors"][i]["max"] = json!([1, 1, 0]);
                    d["meshes"][0]["primitives"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!({"mode":mode,"attributes":{"POSITION":i}}));
                },
                |path| {
                    let m = load_posed(path, &Pose::default()).unwrap().mesh;
                    assert_eq!(m.triangles, [[0, 1, 2], [3, 4, 5], last]);
                },
            );
        }
    }

    #[test]
    fn skin_uses_the_fifth_joint() {
        scene(
            |d, b, _| {
                d["nodes"] = json!([{"mesh":0,"skin":0},{},{},{},{},{"translation":[1,0,0]}]);
                d["scenes"][0]["nodes"] = json!([0, 1, 2, 3, 4, 5]);
                d["skins"] = json!([{"joints":[1,2,3,4,5]}]);
                for (set, joints, weights) in [
                    (0, [0, 1, 2, 3], [0.2; 4]),
                    (1, [4, 0, 0, 0], [0.2, 0., 0., 0.]),
                ] {
                    let j = accessor(d, b, "VEC4", &[0.; 12]);
                    d["accessors"][j]["componentType"] = json!(5121);
                    let offset = b.len() - 48;
                    b[offset..offset + 12].copy_from_slice(&joints.repeat(3));
                    let w = accessor(d, b, "VEC4", &weights.repeat(3));
                    let attrs = &mut d["meshes"][0]["primitives"][0]["attributes"];
                    attrs[format!("JOINTS_{set}")] = json!(j);
                    attrs[format!("WEIGHTS_{set}")] = json!(w);
                }
            },
            |path| {
                let m = load_posed(path, &Pose::default()).unwrap().mesh;
                assert_eq!(m.positions[0].x, 200.);
            },
        );
    }

    #[test]
    fn material_selects_second_uv_set() {
        scene(
            |d, b, dir| {
                let first = accessor(d, b, "VEC2", &[0.; 6]);
                let second = accessor(d, b, "VEC2", &[0.75; 6]);
                d["meshes"][0]["primitives"][0] = json!({"material":0,"attributes":{"POSITION":0,"TEXCOORD_0":first,"TEXCOORD_1":second}});
                d["materials"] =
                    json!([{"pbrMetallicRoughness":{"baseColorTexture":{"index":0,"texCoord":1}}}]);
                d["textures"] = json!([{"source":0}]);
                d["images"] = json!([{"uri":"two.png"}]);
                image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255])
                    .unwrap()
                    .save(dir.join("two.png"))
                    .unwrap();
            },
            |path| {
                let model = load_posed(path, &Pose::default()).unwrap();
                assert_eq!(model.mesh.uvs[0][0], [0.75; 2]);
                assert_eq!(
                    model.mesh.triangle_color(0, &model.materials),
                    [0, 0, 255, 255]
                );
            },
        );
    }

    #[test]
    fn axes_keep_handedness() {
        let x = gltf_to_print(Vec3::X);
        let y = gltf_to_print(Vec3::Y);
        let z = gltf_to_print(Vec3::Z);
        assert!((x.normalize().cross(y.normalize()) - z.normalize()).length() < 1e-6);
        assert_eq!(y, Vec3::new(0.0, 0.0, 1000.0)); // glTF up is print up
    }

    #[test]
    fn samples_linear_and_clamps() {
        let times = [0.0, 1.0];
        let vals = [0.0f32, 10.0];
        let l = |a: f32, b: f32, f: f32| a + (b - a) * f;
        assert_eq!(
            sample(&times, &vals, 0.5, Interpolation::Linear, l),
            Some(5.0)
        );
        assert_eq!(
            sample(&times, &vals, 9.0, Interpolation::Linear, l),
            Some(10.0)
        );
        assert_eq!(
            sample(&times, &vals, 0.5, Interpolation::Step, l),
            Some(0.0)
        );
    }
}
