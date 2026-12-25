// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! FBX 7.4 export (binary or ASCII) for meshes and skinned characters.
//!
//! The document is built once as a node tree and then written as **binary**
//! (what Unreal, Blender and Maya all read; Blender refuses ASCII FBX) or
//! **ASCII** (readable, used by tests). A mesh with no skinning influences is
//! one `Mesh` model. A skinned mesh adds a `LimbNode` model (+ `NodeAttribute`)
//! per bone named after the bone, a `Skin` deformer, one `Cluster` per weighted
//! bone, and a `BindPose`.
//!
//! **Weights are written in full**: every influence of every vertex (duplicate
//! bones merged), with no 4-per-vertex cap. That is the reason to pick FBX over
//! glTF for Unreal Engine, whose glTF importer reads only `JOINTS_0`/`WEIGHTS_0`.
//!
//! Space matches the glTF exporter (Y/Z swap, same bone rotations, same UE2
//! upright tilt) and converts distances to **centimetres**: `GlobalSettings` declares
//! `UnitScaleFactor` 1 (= 1 cm).
//! The Y/Z swap turns Unreal's left-handed Z-up into FBX's right-handed Y-up.

use std::fmt::Write as _;
use std::io::Write as _;

use crate::error::{ParseError, Result};
use crate::export::gltf::{rotator_to_gltf_quat, transform_rotation};
use crate::ir::animation::is_identity_scale;
use crate::ir::math::{compose, mat4_inverse, mat4_mul, quat_to_matrix, IDENTITY};
use crate::ir::scale::{fbx_scale_to_cm, ExportScaleMode};
use crate::ir::{IrAnimSequence, IrBoneTrack, IrCharacter, IrSkeletalMesh, IrSkeleton};

/// How the FBX document is written to bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FbxFormat {
    /// Binary FBX 7.4: the form every DCC tool and Unreal Engine reads.
    Binary,
    /// ASCII FBX 7.4: human-readable; Blender cannot import it.
    Ascii,
}

/// Export a mesh (static or skinned) as FBX 7.4 ASCII text. A skinned mesh
/// uses its own embedded skeleton.
pub fn export_mesh(mesh: &IrSkeletalMesh) -> Result<String> {
    export_mesh_with_scale(mesh, ExportScaleMode::Physical)
}

pub fn export_mesh_with_scale(
    mesh: &IrSkeletalMesh,
    scale_mode: ExportScaleMode,
) -> Result<String> {
    Ok(to_ascii(&mesh_document(
        mesh,
        mesh_scale(mesh, scale_mode),
    )?))
}

/// Export a mesh (static or skinned) as FBX 7.4 in the given format.
pub fn export_mesh_as(mesh: &IrSkeletalMesh, format: FbxFormat) -> Result<Vec<u8>> {
    export_mesh_as_with_scale(mesh, format, ExportScaleMode::Physical)
}

pub fn export_mesh_as_with_scale(
    mesh: &IrSkeletalMesh,
    format: FbxFormat,
    scale_mode: ExportScaleMode,
) -> Result<Vec<u8>> {
    Ok(serialize(
        &mesh_document(mesh, mesh_scale(mesh, scale_mode))?,
        format,
    ))
}

/// Export a character's skinned mesh, skeleton, full skin weights and bind
/// pose; with `animations`, also one take (`AnimationStack`) per skeletal
/// animation. `material_names` names the material slots (missing entries
/// become `Mat<i>`).
///
/// Unreal imports every take of one file at the file's single frame rate, so
/// a file mixing sequences of different rates loses exact keys there; for
/// Unreal write the mesh without takes and each sequence with
/// [`export_animation`].
pub fn export_character(
    character: &IrCharacter,
    material_names: &[String],
    animations: bool,
    format: FbxFormat,
) -> Result<Vec<u8>> {
    export_character_with_scale(
        character,
        material_names,
        animations,
        format,
        ExportScaleMode::Physical,
    )
}

pub fn export_character_with_scale(
    character: &IrCharacter,
    material_names: &[String],
    animations: bool,
    format: FbxFormat,
    scale_mode: ExportScaleMode,
) -> Result<Vec<u8>> {
    let mesh = &character.mesh;
    let skeleton = is_skinned(mesh, &character.skeleton).then_some(&character.skeleton);
    let takes: &[IrAnimSequence] = if animations {
        &character.animations
    } else {
        &[]
    };
    let doc = build_document(
        Some(mesh),
        skeleton,
        upright(mesh),
        material_names,
        takes,
        mesh_scale(mesh, scale_mode),
    )?;
    Ok(serialize(&doc, format))
}

/// Export one animation as its own FBX: the character's skeleton and bind
/// pose (no mesh) plus one take, with the file frame rate set to the
/// sequence's own key rate so Unreal samples exactly on the source keys.
/// This is the layout Unreal's importer expects for animations of an
/// already-imported skeletal mesh.
pub fn export_animation(
    character: &IrCharacter,
    sequence: &IrAnimSequence,
    format: FbxFormat,
) -> Result<Vec<u8>> {
    export_animation_with_scale(character, sequence, format, ExportScaleMode::Physical)
}

pub fn export_animation_with_scale(
    character: &IrCharacter,
    sequence: &IrAnimSequence,
    format: FbxFormat,
    scale_mode: ExportScaleMode,
) -> Result<Vec<u8>> {
    let doc = build_document(
        None,
        Some(&character.skeleton),
        upright(&character.mesh),
        &[],
        std::slice::from_ref(sequence),
        mesh_scale(&character.mesh, scale_mode),
    )?;
    Ok(serialize(&doc, format))
}

/// A UE2 RotOrigin tilt stands the model up. glTF puts it on the mesh node;
/// FBX bakes it into the vertices and every bone's bind transform instead.
fn upright(mesh: &IrSkeletalMesh) -> Option<[f32; 16]> {
    mesh.legacy_placement
        .and_then(|p| p.upright_rotator())
        .map(|r| quat_to_matrix(rotator_to_gltf_quat(r)))
}

fn mesh_scale(mesh: &IrSkeletalMesh, mode: ExportScaleMode) -> f32 {
    fbx_scale_to_cm(mesh.meters_per_uu, mesh.legacy_placement.as_ref(), mode)
}

fn mesh_document(mesh: &IrSkeletalMesh, scale_to_cm: f32) -> Result<Vec<Node>> {
    let skeleton = is_skinned(mesh, &mesh.skeleton).then_some(&mesh.skeleton);
    build_document(Some(mesh), skeleton, upright(mesh), &[], &[], scale_to_cm)
}

/// The frame rate a sequence's keys sit on: its own `rate` when every key
/// time is a whole frame at it, else the smallest of the key spacing and the
/// common video rates that fits every key, else 30.
fn sample_rate(seq: &IrAnimSequence) -> f32 {
    let times = || seq.tracks.iter().flat_map(|t| t.times.iter().copied());
    let min_step = seq
        .tracks
        .iter()
        .flat_map(|t| t.times.windows(2).map(|w| w[1] - w[0]))
        .filter(|d| *d > 1e-6)
        .fold(f32::INFINITY, f32::min);
    let fits = |r: f32| {
        times().all(|t| {
            let f = f64::from(t) * f64::from(r);
            (f - f.round()).abs() < 1e-3
        })
    };
    let mut candidates = vec![seq.rate];
    let mut others = vec![1.0 / min_step];
    others.extend(TIME_MODES.map(|(rate, _)| rate));
    others.retain(|r| r.is_finite() && *r > 0.0);
    others.sort_by(f32::total_cmp);
    candidates.extend(others);
    candidates
        .into_iter()
        .filter(|r| r.is_finite() && *r > 0.0)
        // Snap tiny float noise (e.g. 1/0.033333) to a clean rate.
        .map(|r| {
            if (r - r.round()).abs() < 1e-3 {
                r.round()
            } else {
                r
            }
        })
        .find(|&r| fits(r))
        .unwrap_or(30.0)
}

/// A track resampled at every frame `0..=frames` of `rate` (lerp for
/// translation and scale, shortest-path slerp for rotation). Returns `None`
/// when it already has one key per frame or a single key.
fn bake_track(track: &IrBoneTrack, rate: f64, frames: usize) -> Option<IrBoneTrack> {
    let times = &track.times;
    let on_grid = times.len() == frames + 1
        && times
            .iter()
            .enumerate()
            .all(|(k, &t)| (f64::from(t) * rate - k as f64).abs() < 1e-3);
    if times.len() < 2 || on_grid {
        return None;
    }
    let mut out = IrBoneTrack::new(track.bone);
    for k in 0..=frames {
        let t = (k as f64 / rate) as f32;
        let hi = times.partition_point(|&x| x <= t).min(times.len() - 1);
        let lo = hi.saturating_sub(1);
        let a = if t <= times[0] {
            0.0
        } else if t >= times[times.len() - 1] {
            1.0
        } else {
            ((t - times[lo]) / (times[hi] - times[lo]).max(1e-9)).clamp(0.0, 1.0)
        };
        let (lo, hi) = if t <= times[0] { (0, 0) } else { (lo, hi) };
        let at = |n: usize, i: usize| i.min(n.saturating_sub(1));
        out.times.push(t);
        if !track.translations.is_empty() {
            let n = track.translations.len();
            let (p0, p1) = (track.translations[at(n, lo)], track.translations[at(n, hi)]);
            out.translations
                .push(std::array::from_fn(|i| p0[i] + (p1[i] - p0[i]) * a));
        }
        if !track.scales.is_empty() {
            let n = track.scales.len();
            let (s0, s1) = (track.scales[at(n, lo)], track.scales[at(n, hi)]);
            out.scales
                .push(std::array::from_fn(|i| s0[i] + (s1[i] - s0[i]) * a));
        }
        if !track.rotations.is_empty() {
            let n = track.rotations.len();
            out.rotations.push(slerp(
                track.rotations[at(n, lo)],
                track.rotations[at(n, hi)],
                a,
            ));
        }
    }
    Some(out)
}

fn slerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let a = a.map(f64::from);
    let mut b = b.map(f64::from);
    let mut dot: f64 = (0..4).map(|i| a[i] * b[i]).sum();
    if dot < 0.0 {
        b = b.map(|v| -v);
        dot = -dot;
    }
    let t = f64::from(t);
    let (wa, wb) = if dot > 0.9995 {
        (1.0 - t, t)
    } else {
        let theta = dot.min(1.0).acos();
        let s = theta.sin();
        (((1.0 - t) * theta).sin() / s, (t * theta).sin() / s)
    };
    let q: [f64; 4] = std::array::from_fn(|i| wa * a[i] + wb * b[i]);
    let len = q.iter().map(|v| v * v).sum::<f64>().sqrt().max(1e-12);
    q.map(|v| (v / len) as f32)
}

/// FBX `TimeMode` values with a fixed rate. Unreal's importer reads the
/// rate from `TimeMode` alone: a custom mode (14) comes in at the wrong rate
/// whatever `CustomFrameRate` says, so only these are written.
const TIME_MODES: [(f32, i32); 11] = [
    (24.0, 11),
    (25.0, 10),
    (30.0, 6),
    (48.0, 5),
    (50.0, 4),
    (60.0, 3),
    (72.0, 16),
    (96.0, 15),
    (100.0, 2),
    (120.0, 1),
    (1000.0, 12),
];

/// Document frame rate and its `TimeMode` for a set of takes: the standard
/// rate that the most takes' key rates divide (so their source keys land on
/// frames; other takes are resampled), lowest first on ties. When no take
/// fits any standard rate (35, 45, 51 fps...), the most common take rate in
/// custom mode: exact keys, but Unreal must be told the rate at import (its
/// importer reads only standard `TimeMode`s; see
/// [`unreal_import_frame_rate`]). 30 when no take has two keys. Takes whose
/// tracks hold one key each fit any rate and do not vote.
fn document_rate(animations: &[IrAnimSequence]) -> (f32, i32) {
    let rates: Vec<f32> = animations
        .iter()
        .filter(|a| a.tracks.iter().any(|t| t.times.len() > 1))
        .map(sample_rate)
        .collect();
    let divides = |std: f32, r: f32| {
        let k = f64::from(std) / f64::from(r);
        (k - k.round()).abs() < 1e-4
    };
    let mut best = (30.0, 6);
    let mut best_count = 0;
    for &(std, mode) in &TIME_MODES {
        let count = rates.iter().filter(|&&r| divides(std, r)).count();
        if count > best_count {
            (best, best_count) = ((std, mode), count);
        }
    }
    if best_count == 0 && !rates.is_empty() {
        let mut counts: Vec<(f32, usize)> = Vec::new();
        for &r in &rates {
            match counts.iter_mut().find(|(c, _)| *c == r) {
                Some(e) => e.1 += 1,
                None => counts.push((r, 1)),
            }
        }
        if let Some((r, _)) = counts.into_iter().max_by_key(|&(_, n)| n) {
            return (r, CUSTOM_TIME_MODE);
        }
    }
    best
}

/// `TimeMode` eCustom: the rate is `CustomFrameRate`.
const CUSTOM_TIME_MODE: i32 = 14;

/// The frame rate Unreal must be told when importing [`export_animation`]'s
/// file for `sequence` ("Custom Bone Animation Sample Rate" in the
/// Interchange animation pipeline), or `None` when the file uses a standard
/// rate Unreal reads by itself. Unreal ignores `CustomFrameRate`, so such a
/// take imported without it comes in at the wrong rate.
pub fn unreal_import_frame_rate(sequence: &IrAnimSequence) -> Option<f32> {
    let (rate, mode) = document_rate(std::slice::from_ref(sequence));
    (mode == CUSTOM_TIME_MODE).then_some(rate)
}

fn serialize(doc: &[Node], format: FbxFormat) -> Vec<u8> {
    match format {
        FbxFormat::Binary => to_binary(doc),
        FbxFormat::Ascii => to_ascii(doc).into_bytes(),
    }
}

/// Skinned when there is a skeleton and at least one positive weight.
fn is_skinned(mesh: &IrSkeletalMesh, skeleton: &IrSkeleton) -> bool {
    skeleton.bone_count() > 0
        && mesh
            .vertices
            .iter()
            .flat_map(|v| v.influences.iter())
            .any(|i| i.weight > 0.0)
}

// ---------------------------------------------------------------------------
// Node tree
// ---------------------------------------------------------------------------

/// One FBX property value. `F32`/`F32s` keep `f32` text in ASCII and are
/// written as doubles in binary (FBX geometry and matrices are doubles).
#[derive(Debug, Clone)]
enum Prop {
    Bool(bool),
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
    Str(String),
    I32s(Vec<i32>),
    F32s(Vec<f32>),
    /// Written as `f32` in binary (animation key values).
    F32Raw(Vec<f32>),
    I64s(Vec<i64>),
}

#[derive(Debug, Clone)]
struct Node {
    name: &'static str,
    props: Vec<Prop>,
    children: Vec<Node>,
}

impl Node {
    fn new(name: &'static str, props: Vec<Prop>) -> Self {
        Node {
            name,
            props,
            children: Vec::new(),
        }
    }
    fn with(mut self, children: Vec<Node>) -> Self {
        self.children = children;
        self
    }
}

fn s(v: impl Into<String>) -> Prop {
    Prop::Str(v.into())
}

fn leaf(name: &'static str, prop: Prop) -> Node {
    Node::new(name, vec![prop])
}

/// An object name: `Name\0\x01Class` in binary, `"Class::Name"` in ASCII.
fn object_name(name: &str, class: &str) -> Prop {
    s(format!("{name}\0\x01{class}"))
}

/// A `Properties70` `P` record.
fn p70(name: &str, ty: &str, label: &str, flags: &str, values: Vec<Prop>) -> Node {
    let mut props = vec![s(name), s(ty), s(label), s(flags)];
    props.extend(values);
    Node::new("P", props)
}

fn p_f32x3(name: &str, v: [f32; 3]) -> Node {
    p70(
        name,
        name,
        "",
        "A",
        v.iter().map(|&x| Prop::F32(x)).collect(),
    )
}

// ---------------------------------------------------------------------------
// Document
// ---------------------------------------------------------------------------

fn build_document(
    mesh: Option<&IrSkeletalMesh>,
    skeleton: Option<&IrSkeleton>,
    upright: Option<[f32; 16]>,
    material_names: &[String],
    animations: &[IrAnimSequence],
    scale_to_cm: f32,
) -> Result<Vec<Node>> {
    let bones = skeleton.map_or(0, |s| s.bone_count());
    let time_mode = document_rate(animations);
    let globals = skeleton
        .map(|s| bind_globals(s, upright, scale_to_cm))
        .transpose()?
        .unwrap_or_default();
    let clusters = match (skeleton, mesh) {
        (Some(s), Some(m)) => cluster_weights(m, s.bone_count()),
        _ => Vec::new(),
    };
    let weighted: Vec<usize> = (0..clusters.len())
        .filter(|&b| !clusters[b].0.is_empty())
        .collect();

    // Object ids: sequential, deterministic.
    let mut next = 0i64;
    let mut alloc = || {
        next += 1;
        next
    };
    let mesh_model = alloc();
    let geometry = alloc();
    let bone_models: Vec<i64> = (0..bones).map(|_| alloc()).collect();
    let bone_attrs: Vec<i64> = (0..bones).map(|_| alloc()).collect();
    let skin = alloc();
    let cluster_ids: Vec<i64> = weighted.iter().map(|_| alloc()).collect();
    let pose = alloc();
    let materials: Vec<i64> = (0..mesh.map_or(0, |m| m.materials.len()))
        .map(|_| alloc())
        .collect();
    let mut property_links: Vec<(i64, i64, &'static str)> = Vec::new();
    let mut anim = AnimCounts::default();

    let bone_names = skeleton.map(unique_bone_names).unwrap_or_default();

    let mut objects = Vec::new();
    let mut links: Vec<(i64, i64)> = Vec::new();
    if let Some(mesh) = mesh {
        objects.push(geometry_node(geometry, mesh, upright, scale_to_cm)?);
        objects.push(mesh_model_node(mesh_model, &mesh.name));
        links.extend([(mesh_model, 0), (geometry, mesh_model)]);
    }
    if let Some(skeleton) = skeleton {
        for (i, bone) in skeleton.bones.iter().enumerate() {
            let parent = usize::try_from(bone.parent).ok();
            // Decompose rotation before scale, including for zero or negative axes.
            let mut local = compose(
                transform_position(&bone.bind_translation, scale_to_cm),
                transform_rotation(super::bind_rotation(bone.bind_rotation)),
                [1.0; 3],
            );
            if let (None, Some(u)) = (parent, upright) {
                local = mat4_mul(u, local);
            }
            objects.push(bone_model_node(
                bone_models[i],
                &bone_names[i],
                &local,
                transform_scale(bone.bind_scale),
            ));
            objects.push(
                Node::new(
                    "NodeAttribute",
                    vec![
                        Prop::I64(bone_attrs[i]),
                        object_name("", "NodeAttribute"),
                        s("LimbNode"),
                    ],
                )
                .with(vec![leaf("TypeFlags", s("Skeleton"))]),
            );
            links.push((bone_models[i], parent.map_or(0, |p| bone_models[p])));
            links.push((bone_attrs[i], bone_models[i]));
        }
        if mesh.is_some() {
            objects.push(
                Node::new(
                    "Deformer",
                    vec![Prop::I64(skin), object_name("Skin", "Deformer"), s("Skin")],
                )
                .with(vec![
                    leaf("Version", Prop::I32(101)),
                    leaf("Link_DeformAcuracy", Prop::F64(50.0)),
                    leaf("SkinningType", s("Linear")),
                ]),
            );
            links.push((skin, geometry));
        }
        for (k, &b) in weighted.iter().enumerate() {
            let name = &bone_names[b];
            let (indexes, weights) = &clusters[b];
            // `TransformLink` is the bone's global bind matrix. `Transform` is
            // the mesh's bind matrix in that bone's space (the file stores
            // inverse(TransformLink) * mesh; the mesh sits at the origin), i.e.
            // the inverse bind matrix, as Blender's exporter and ufbx read it.
            objects.push(
                Node::new(
                    "Deformer",
                    vec![
                        Prop::I64(cluster_ids[k]),
                        object_name(name, "SubDeformer"),
                        s("Cluster"),
                    ],
                )
                .with(vec![
                    leaf("Version", Prop::I32(100)),
                    Node::new("UserData", vec![s(""), s("")]),
                    leaf("Indexes", Prop::I32s(indexes.clone())),
                    leaf("Weights", Prop::F32s(weights.clone())),
                    leaf("Transform", Prop::F32s(mat4_inverse(globals[b]).to_vec())),
                    leaf("TransformLink", Prop::F32s(globals[b].to_vec())),
                ]),
            );
            links.push((cluster_ids[k], skin));
            links.push((bone_models[b], cluster_ids[k]));
        }
        let mut pose_nodes = vec![
            leaf("Type", s("BindPose")),
            leaf("Version", Prop::I32(100)),
            leaf(
                "NbPoseNodes",
                Prop::I32(i32::from(mesh.is_some()) + bones as i32),
            ),
        ];
        let pose_node = |id: i64, m: &[f32; 16]| {
            Node::new("PoseNode", vec![]).with(vec![
                leaf("Node", Prop::I64(id)),
                leaf("Matrix", Prop::F32s(m.to_vec())),
            ])
        };
        if mesh.is_some() {
            pose_nodes.push(pose_node(mesh_model, &IDENTITY));
        }
        for (b, m) in bone_models.iter().zip(&globals) {
            pose_nodes.push(pose_node(*b, m));
        }
        objects.push(
            Node::new(
                "Pose",
                vec![
                    Prop::I64(pose),
                    object_name("BindPose", "Pose"),
                    s("BindPose"),
                ],
            )
            .with(pose_nodes),
        );
        anim = add_animations(
            &mut objects,
            &mut links,
            &mut property_links,
            &mut next,
            skeleton,
            &bone_models,
            upright,
            animations,
            time_mode.0,
            scale_to_cm,
        );
    }
    for (i, &id) in materials.iter().enumerate() {
        let fallback = format!("Mat{i}");
        let name = fbx_name(
            material_names
                .get(i)
                .map_or(fallback.as_str(), |s| s.as_str()),
            &fallback,
        );
        objects.push(material_node(id, &name));
        links.push((id, mesh_model));
    }

    let connections = links
        .into_iter()
        .map(|(child, parent)| Node::new("C", vec![s("OO"), Prop::I64(child), Prop::I64(parent)]))
        .chain(property_links.into_iter().map(|(child, parent, property)| {
            Node::new(
                "C",
                vec![s("OP"), Prop::I64(child), Prop::I64(parent), s(property)],
            )
        }))
        .collect();
    Ok(vec![
        header_node(),
        global_settings_node(time_mode),
        Node::new("Documents", vec![]).with(vec![
            leaf("Count", Prop::I32(1)),
            Node::new("Document", vec![Prop::I64(1000), s(""), s("Scene")]).with(vec![
                Node::new("Properties70", vec![]),
                leaf("RootNode", Prop::I64(0)),
            ]),
        ]),
        Node::new("References", vec![]),
        definitions_node(
            mesh.is_some(),
            bones,
            weighted.len(),
            materials.len(),
            skeleton.is_some(),
            &anim,
        ),
        Node::new("Objects", vec![]).with(objects),
        Node::new("Connections", vec![]).with(connections),
    ])
}

#[derive(Debug, Default)]
struct AnimCounts {
    stacks: usize,
    curve_nodes: usize,
    curves: usize,
}

/// FBX time units per second (`KTime`).
const KTIME_PER_SECOND: f64 = 46_186_158_000.0;
/// Linear keys, as Blender writes them: interpolation linear (`1 << 2`) plus
/// its tangent-mode bits, with its matching `KeyAttrDataFloat`.
const KEY_ATTR_FLAGS: i32 = (1 << 2) | (1 << 8) | (1 << 13) | (1 << 14);
const KEY_ATTR_DATA: [f32; 4] = [0.0, 0.0, 9.419_963e-30, 0.0];

/// One `AnimationStack` + `AnimationLayer` per sequence; per animated bone a
/// curve node for each animated translation, rotation or scale, with
/// one linear `AnimationCurve` per axis. Keys go through the same bone math
/// as the bind pose (glTF rotation/position mapping, upright tilt on roots),
/// so frame times and poses match the glTF export.
#[allow(clippy::too_many_arguments)]
fn add_animations(
    objects: &mut Vec<Node>,
    links: &mut Vec<(i64, i64)>,
    property_links: &mut Vec<(i64, i64, &'static str)>,
    next: &mut i64,
    skeleton: &IrSkeleton,
    bone_models: &[i64],
    upright: Option<[f32; 16]>,
    animations: &[IrAnimSequence],
    frame_rate: f32,
    scale_to_cm: f32,
) -> AnimCounts {
    let mut alloc = || {
        *next += 1;
        *next
    };
    let mut counts = AnimCounts::default();
    let mut used_names = std::collections::HashSet::new();
    let rate = f64::from(frame_rate);
    for (si, seq) in animations.iter().enumerate() {
        let Some((frames, tracks)) = take_tracks(seq, skeleton, rate) else {
            continue;
        };
        let mut name = fbx_name(&seq.name, &format!("Anim{si}"));
        let base = name.clone();
        let mut n = 2;
        while !used_names.insert(name.clone()) {
            name = format!("{base}_{n}");
            n += 1;
        }
        let stop = (frames as f64 / rate) as f32;
        // Keys that sit on a frame of the take's rate are written exactly on
        // that frame, so float noise never leaves Unreal a sub-frame length.
        let ktime = |t: f32| {
            let frame = f64::from(t) * rate;
            let snapped = if (frame - frame.round()).abs() < 1e-3 {
                frame.round() / rate
            } else {
                f64::from(t)
            };
            (snapped * KTIME_PER_SECOND).round() as i64
        };

        let stack = alloc();
        let layer = alloc();
        let time = |p: &str, v: i64| p70(p, "KTime", "Time", "", vec![Prop::I64(v)]);
        objects.push(
            Node::new(
                "AnimationStack",
                vec![Prop::I64(stack), object_name(&name, "AnimStack"), s("")],
            )
            .with(vec![Node::new("Properties70", vec![]).with(vec![
                time("LocalStart", 0),
                time("LocalStop", ktime(stop)),
                time("ReferenceStart", 0),
                time("ReferenceStop", ktime(stop)),
            ])]),
        );
        objects.push(Node::new(
            "AnimationLayer",
            vec![
                Prop::I64(layer),
                object_name("BaseLayer", "AnimLayer"),
                s(""),
            ],
        ));
        links.push((layer, stack));
        counts.stacks += 1;

        for track in &tracks {
            let track = track.as_ref();
            let mut translations = Vec::with_capacity(track.times.len());
            let mut rotations = Vec::with_capacity(track.times.len());
            let mut prev = None;
            for local in key_locals(track, skeleton, upright, scale_to_cm) {
                let euler = euler_xyz_near(&local, prev);
                prev = Some(euler);
                translations.push([local[12], local[13], local[14]]);
                rotations.push(euler.map(|a| a as f32));
            }
            let times: Vec<i64> = track.times.iter().map(|&t| ktime(t)).collect();
            let mut scales = Vec::new();
            let bind_scale_non_identity = !is_identity_scale(skeleton.bones[track.bone].bind_scale);
            if !track.scales.is_empty()
                && (bind_scale_non_identity || track.scales.iter().any(|&s| !is_identity_scale(s)))
            {
                scales.extend(
                    (0..times.len())
                        .map(|k| transform_scale(track.scales[k.min(track.scales.len() - 1)])),
                );
            }
            let channels = [
                (
                    "T",
                    "Lcl Translation",
                    !track.translations.is_empty(),
                    &translations,
                ),
                ("R", "Lcl Rotation", !track.rotations.is_empty(), &rotations),
                ("S", "Lcl Scaling", !scales.is_empty(), &scales),
            ];
            for (short, property, present, values) in channels {
                if !present {
                    continue;
                }
                let node = alloc();
                let axes = ["d|X", "d|Y", "d|Z"];
                objects.push(
                    Node::new(
                        "AnimationCurveNode",
                        vec![Prop::I64(node), object_name(short, "AnimCurveNode"), s("")],
                    )
                    .with(vec![Node::new("Properties70", vec![]).with(
                        (0..3)
                            .map(|a| p70(axes[a], "Number", "", "A", vec![Prop::F32(values[0][a])]))
                            .collect(),
                    )]),
                );
                links.push((node, layer));
                property_links.push((node, bone_models[track.bone], property));
                counts.curve_nodes += 1;
                for (a, axis) in axes.iter().enumerate() {
                    let curve = alloc();
                    objects.push(
                        Node::new(
                            "AnimationCurve",
                            vec![Prop::I64(curve), object_name("", "AnimCurve"), s("")],
                        )
                        .with(vec![
                            leaf("Default", Prop::F32(values[0][a])),
                            leaf("KeyVer", Prop::I32(4008)),
                            leaf("KeyTime", Prop::I64s(times.clone())),
                            leaf(
                                "KeyValueFloat",
                                Prop::F32Raw(values.iter().map(|v| v[a]).collect()),
                            ),
                            leaf("KeyAttrFlags", Prop::I32s(vec![KEY_ATTR_FLAGS])),
                            leaf("KeyAttrDataFloat", Prop::F32Raw(KEY_ATTR_DATA.to_vec())),
                            leaf("KeyAttrRefCount", Prop::I32s(vec![times.len() as i32])),
                        ]),
                    );
                    property_links.push((curve, node, axis));
                    counts.curves += 1;
                }
            }
        }
    }
    counts
}

/// Bone bind transforms in FBX space (column-major, cm): the glTF exporter's
/// local TRS chain without its metre scale, then the upright tilt.
fn bind_globals(
    skeleton: &IrSkeleton,
    upright: Option<[f32; 16]>,
    scale_to_cm: f32,
) -> Result<Vec<[f32; 16]>> {
    let mut global = vec![IDENTITY; skeleton.bone_count()];
    for i in super::bind_order(skeleton)? {
        let bone = &skeleton.bones[i];
        let local = compose(
            transform_position(&bone.bind_translation, scale_to_cm),
            transform_rotation(super::bind_rotation(bone.bind_rotation)),
            transform_scale(bone.bind_scale),
        );
        let parent = if bone.parent < 0 {
            upright.unwrap_or(IDENTITY)
        } else {
            global[bone.parent as usize]
        };
        global[i] = mat4_mul(parent, local);
    }
    Ok(global)
}

/// Per bone: the vertices it moves and their weights. Duplicate influences on
/// one vertex are merged; zero weights are dropped; nothing is capped.
fn cluster_weights(mesh: &IrSkeletalMesh, bones: usize) -> Vec<(Vec<i32>, Vec<f32>)> {
    let mut per_bone = vec![(Vec::new(), Vec::new()); bones];
    for (vi, v) in mesh.vertices.iter().enumerate() {
        let mut merged: Vec<(u32, f32)> = Vec::with_capacity(v.influences.len());
        for inf in &v.influences {
            match merged.iter_mut().find(|(b, _)| *b == inf.bone) {
                Some(e) => e.1 += inf.weight,
                None => merged.push((inf.bone, inf.weight)),
            }
        }
        for (bone, w) in merged {
            if w > 0.0 {
                if let Some((idx, ws)) = per_bone.get_mut(bone as usize) {
                    idx.push(vi as i32);
                    ws.push(w);
                }
            }
        }
    }
    per_bone
}

fn header_node() -> Node {
    let stamp = [
        ("Version", 1000),
        ("Year", 2026),
        ("Month", 1),
        ("Day", 1),
        ("Hour", 0),
        ("Minute", 0),
        ("Second", 0),
        ("Millisecond", 0),
    ]
    .into_iter()
    .map(|(k, v)| leaf(k, Prop::I32(v)))
    .collect();
    Node::new("FBXHeaderExtension", vec![]).with(vec![
        leaf("FBXHeaderVersion", Prop::I32(1003)),
        leaf("FBXVersion", Prop::I32(FBX_VERSION as i32)),
        leaf("EncryptionType", Prop::I32(0)),
        Node::new("CreationTimeStamp", vec![]).with(stamp),
        leaf("Creator", s("unrealizer")),
    ])
}

fn global_settings_node((frame_rate, mode): (f32, i32)) -> Node {
    let int = |name: &str, v: i32| p70(name, "int", "Integer", "", vec![Prop::I32(v)]);
    let num = |name: &str, v: f64| p70(name, "double", "Number", "", vec![Prop::F64(v)]);
    Node::new("GlobalSettings", vec![]).with(vec![
        leaf("Version", Prop::I32(1000)),
        Node::new("Properties70", vec![]).with(vec![
            int("UpAxis", 1),
            int("UpAxisSign", 1),
            int("FrontAxis", 2),
            int("FrontAxisSign", 1),
            int("CoordAxis", 0),
            int("CoordAxisSign", 1),
            // Distances are already in centimetres.
            num("UnitScaleFactor", 1.0),
            num("OriginalUnitScaleFactor", 1.0),
            // eCustom: keys sit at the source sequences' own frame times.
            p70("TimeMode", "enum", "", "", vec![Prop::I32(mode)]),
            num("CustomFrameRate", f64::from(frame_rate)),
        ]),
    ])
}

fn definitions_node(
    has_mesh: bool,
    bones: usize,
    clusters: usize,
    materials: usize,
    skinned: bool,
    anim: &AnimCounts,
) -> Node {
    let mut types: Vec<(&str, usize)> = vec![
        ("GlobalSettings", 1),
        ("Model", usize::from(has_mesh) + bones),
    ];
    if has_mesh {
        types.push(("Geometry", 1));
    }
    if materials > 0 {
        types.push(("Material", materials));
    }
    if skinned {
        types.push(("NodeAttribute", bones));
        if has_mesh {
            types.push(("Deformer", 1 + clusters));
        }
        types.push(("Pose", 1));
    }
    if anim.stacks > 0 {
        types.push(("AnimationStack", anim.stacks));
        types.push(("AnimationLayer", anim.stacks));
        types.push(("AnimationCurveNode", anim.curve_nodes));
        types.push(("AnimationCurve", anim.curves));
    }
    let total = types.iter().map(|t| t.1).sum::<usize>() as i32;
    let mut children = vec![
        leaf("Version", Prop::I32(100)),
        leaf("Count", Prop::I32(total)),
    ];
    for (name, count) in types {
        children.push(
            Node::new("ObjectType", vec![s(name)])
                .with(vec![leaf("Count", Prop::I32(count as i32))]),
        );
    }
    Node::new("Definitions", vec![]).with(children)
}

fn geometry_node(
    id: i64,
    mesh: &IrSkeletalMesh,
    upright: Option<[f32; 16]>,
    scale_to_cm: f32,
) -> Result<Node> {
    let place = |p: [f32; 3]| upright.map_or(p, |u| apply(&u, p));

    let mut verts = Vec::with_capacity(mesh.vertices.len() * 3);
    for v in &mesh.vertices {
        verts.extend_from_slice(&place(transform_position(&v.position, scale_to_cm)));
    }
    let poly: Vec<i32> = mesh
        .indices
        .iter()
        .enumerate()
        .map(|(i, &idx)| {
            if i % 3 == 2 {
                -(idx as i32) - 1
            } else {
                idx as i32
            }
        })
        .collect();

    // Meshes without stored normals (UE2 skeletal) get smooth ones, as in glTF.
    let fallback_normals = crate::ir::mesh::has_placeholder_normals(mesh)
        .then(|| crate::ir::mesh::smooth_vertex_normals(mesh));
    let mut normals = Vec::with_capacity(mesh.indices.len() * 3);
    let mut uvs = Vec::with_capacity(mesh.indices.len() * 2);
    for idx in &mesh.indices {
        let v = vert(mesh, *idx)?;
        let n = fallback_normals
            .as_ref()
            .map_or(v.normal, |calc| calc[*idx as usize]);
        normals.extend_from_slice(&place(transform_normal(&n)));
        // Some shipped meshes carry NaN UVs.
        // FBX measures V up from the bottom edge, Unreal and glTF down from the top.
        let [u, v] = v.uv.map(|c| if c.is_finite() { c } else { 0.0 });
        uvs.extend([u, 1.0 - v]);
    }

    let triangles = mesh.indices.len() / 3;
    let mats: Vec<i32> = (0..triangles)
        .map(|tri| {
            let start = tri * 3;
            mesh.sections
                .iter()
                .find(|s| {
                    (s.first_index as usize) <= start
                        && start < (s.first_index as usize + s.index_count as usize)
                })
                .map_or(0, |s| s.material_index)
        })
        .collect();

    let layer_element =
        |kind: &'static str, name: &str, mapping: &str, reference: &str, data: Node| {
            Node::new(kind, vec![Prop::I32(0)]).with(vec![
                leaf("Version", Prop::I32(101)),
                leaf("Name", s(name)),
                leaf("MappingInformationType", s(mapping)),
                leaf("ReferenceInformationType", s(reference)),
                data,
            ])
        };
    let layer_ref = |kind: &str| {
        Node::new("LayerElement", vec![]).with(vec![
            leaf("Type", s(kind)),
            leaf("TypedIndex", Prop::I32(0)),
        ])
    };
    Ok(Node::new(
        "Geometry",
        vec![
            Prop::I64(id),
            object_name(&fbx_name(&mesh.name, "Mesh"), "Geometry"),
            s("Mesh"),
        ],
    )
    .with(vec![
        leaf("Vertices", Prop::F32s(verts)),
        leaf("PolygonVertexIndex", Prop::I32s(poly)),
        leaf("GeometryVersion", Prop::I32(124)),
        layer_element(
            "LayerElementNormal",
            "",
            "ByPolygonVertex",
            "Direct",
            leaf("Normals", Prop::F32s(normals)),
        ),
        layer_element(
            "LayerElementUV",
            "UVMap",
            "ByPolygonVertex",
            "Direct",
            leaf("UV", Prop::F32s(uvs)),
        ),
        layer_element(
            "LayerElementMaterial",
            "",
            "ByPolygon",
            "IndexToDirect",
            leaf("Materials", Prop::I32s(mats)),
        ),
        Node::new("Layer", vec![Prop::I32(0)]).with(vec![
            leaf("Version", Prop::I32(100)),
            layer_ref("LayerElementNormal"),
            layer_ref("LayerElementMaterial"),
            layer_ref("LayerElementUV"),
        ]),
    ]))
}

fn model_node(
    id: i64,
    name: &str,
    kind: &str,
    translation: [f32; 3],
    rotation: [f64; 3],
    scale: [f32; 3],
) -> Node {
    Node::new(
        "Model",
        vec![Prop::I64(id), object_name(name, "Model"), s(kind)],
    )
    .with(vec![
        leaf("Version", Prop::I32(232)),
        Node::new("Properties70", vec![]).with(vec![
            p_f32x3("Lcl Translation", translation),
            p70(
                "Lcl Rotation",
                "Lcl Rotation",
                "",
                "A",
                rotation.iter().map(|&x| Prop::F64(x)).collect(),
            ),
            p_f32x3("Lcl Scaling", scale),
            // RSrs matches the parent-times-local bind transform.
            p70("InheritType", "enum", "", "", vec![Prop::I32(1)]),
        ]),
        leaf("Shading", Prop::Bool(true)),
        leaf("Culling", s("CullingOff")),
    ])
}

fn mesh_model_node(id: i64, name: &str) -> Node {
    model_node(
        id,
        &fbx_name(name, "Mesh"),
        "Mesh",
        [0.0; 3],
        [0.0; 3],
        [1.0; 3],
    )
}

/// A bone: its bind pose as local translation + Euler XYZ rotation (degrees),
/// the form FBX's default rotation order (`eEulerXYZ`) expects.
fn bone_model_node(id: i64, name: &str, local: &[f32; 16], scale: [f32; 3]) -> Node {
    model_node(
        id,
        name,
        "LimbNode",
        [local[12], local[13], local[14]],
        matrix_to_euler_xyz_deg(local),
        scale,
    )
}

fn material_node(id: i64, name: &str) -> Node {
    Node::new(
        "Material",
        vec![Prop::I64(id), object_name(name, "Material"), s("")],
    )
    .with(vec![
        leaf("Version", Prop::I32(102)),
        leaf("ShadingModel", s("phong")),
        leaf("MultiLayer", Prop::I32(0)),
        Node::new("Properties70", vec![]).with(vec![
            p70(
                "DiffuseColor",
                "Color",
                "",
                "A",
                vec![Prop::F64(0.8), Prop::F64(0.8), Prop::F64(0.8)],
            ),
            p70(
                "DiffuseFactor",
                "double",
                "Number",
                "",
                vec![Prop::F64(1.0)],
            ),
        ]),
    ])
}

// ---------------------------------------------------------------------------
// Writers
// ---------------------------------------------------------------------------

const FBX_VERSION: u32 = 7400;

fn to_ascii(doc: &[Node]) -> String {
    let mut out = String::from("; FBX 7.4.0 project file\n");
    for node in doc {
        ascii_node(&mut out, node, 0);
    }
    out
}

fn ascii_node(out: &mut String, node: &Node, depth: usize) {
    let indent = "\t".repeat(depth);
    if let ([array @ (Prop::I32s(_) | Prop::F32s(_) | Prop::F32Raw(_) | Prop::I64s(_))], true) =
        (node.props.as_slice(), node.children.is_empty())
    {
        let (len, values) = match array {
            Prop::I32s(v) => (v.len(), join(v)),
            Prop::F32s(v) | Prop::F32Raw(v) => (v.len(), join(v)),
            Prop::I64s(v) => (v.len(), join(v)),
            _ => unreachable!(),
        };
        let _ = writeln!(
            out,
            "{indent}{}: *{len} {{\n{indent}\ta: {values}\n{indent}}}",
            node.name
        );
        return;
    }
    let _ = write!(out, "{indent}{}: ", node.name);
    for (i, prop) in node.props.iter().enumerate() {
        let text = match prop {
            Prop::Bool(b) => (if *b { "T" } else { "F" }).to_string(),
            Prop::I32(v) => v.to_string(),
            Prop::I64(v) => v.to_string(),
            Prop::F32(v) => v.to_string(),
            Prop::F64(v) => v.to_string(),
            Prop::Str(v) => match v.split_once("\0\x01") {
                Some((name, class)) => format!("\"{class}::{name}\""),
                None => format!("\"{v}\""),
            },
            Prop::I32s(v) => join(v),
            Prop::F32s(v) | Prop::F32Raw(v) => join(v),
            Prop::I64s(v) => join(v),
        };
        if i > 0 {
            out.push_str(if matches!(prop, Prop::Str(_)) {
                ", "
            } else {
                ","
            });
        }
        out.push_str(&text);
    }
    if node.children.is_empty() && !node.props.is_empty() {
        out.push('\n');
        return;
    }
    out.push_str(" {\n");
    for child in &node.children {
        ascii_node(out, child, depth + 1);
    }
    let _ = writeln!(out, "{indent}}}");
}

// Binary FBX 7.4 layout, byte-for-byte the way Blender's exporter writes it
// (io_scene_fbx/encode_bin.py), which Autodesk's FBX SDK reads.
const HEAD_MAGIC: &[u8] = b"Kaydara FBX Binary\x20\x20\x00\x1a\x00";
// A FileId/CreationTime pair the FBX SDK accepts (from Blender).
const FILE_ID: &[u8] = b"\x28\xb3\x2a\xeb\xb6\x24\xcc\xc2\xbf\xc8\xb0\x2a\xa9\x2b\xfc\xf1";
const TIME_ID: &str = "1970-01-01 10:00:00:000";
const FOOT_ID: &[u8] = b"\xfa\xbc\xab\x09\xd0\xc8\xd4\x66\xb1\x76\xfb\x83\x1c\xf7\x26\x7e";
const FOOT_MAGIC: &[u8] = b"\xf8\x5a\x8c\x6a\xde\xf5\xd9\x7e\xec\xe9\x0c\xe3\x75\x8f\x29\x0b";
/// End-of-children marker for FBX < 7500: a node header of zeros.
const SENTINEL: [u8; 13] = [0; 13];
/// Nodes that always end with a null record, children or not (Blender does
/// this; the FBX SDK expects it).
const ALWAYS_SENTINEL: [&str; 2] = ["AnimationStack", "AnimationLayer"];
/// Arrays at least this many bytes long are zlib-compressed.
const COMPRESS_FROM: usize = 128;

fn to_binary(doc: &[Node]) -> Vec<u8> {
    let mut nodes: Vec<Node> = doc.to_vec();
    // The binary header carries file id, time and creator at top level.
    let at = nodes
        .iter()
        .position(|n| n.name == "FBXHeaderExtension")
        .map_or(0, |i| i + 1);
    nodes.splice(
        at..at,
        [
            Node::new("FileId", vec![]),
            leaf("CreationTime", s(TIME_ID)),
            leaf("Creator", s("unrealizer")),
        ],
    );

    let mut out = Vec::with_capacity(1 << 16);
    out.extend_from_slice(HEAD_MAGIC);
    out.extend_from_slice(&FBX_VERSION.to_le_bytes());
    let last = nodes.len() - 1;
    for (i, node) in nodes.iter().enumerate() {
        binary_node(&mut out, node, i == last);
    }
    out.extend_from_slice(&SENTINEL);

    out.extend_from_slice(FOOT_ID);
    out.extend_from_slice(&[0; 4]);
    let pad = match out.len() % 16 {
        0 => 16,
        r => 16 - r,
    };
    out.resize(out.len() + pad, 0);
    out.extend_from_slice(&FBX_VERSION.to_le_bytes());
    out.resize(out.len() + 120, 0);
    out.extend_from_slice(FOOT_MAGIC);
    out
}

fn binary_node(out: &mut Vec<u8>, node: &Node, is_last: bool) {
    let start = out.len();
    out.extend_from_slice(&[0; 12]); // end offset, property count, property bytes
    out.push(node.name.len() as u8);
    out.extend_from_slice(node.name.as_bytes());
    let props_start = out.len();
    let mut props = node.props.len();
    if node.name == "FileId" {
        out.push(b'R');
        out.extend_from_slice(&(FILE_ID.len() as u32).to_le_bytes());
        out.extend_from_slice(FILE_ID);
        props = 1;
    }
    for prop in &node.props {
        binary_prop(out, prop);
    }
    let props_len = out.len() - props_start;
    if !node.children.is_empty() {
        let last = node.children.len() - 1;
        for (i, child) in node.children.iter().enumerate() {
            binary_node(out, child, i == last);
        }
        out.extend_from_slice(&SENTINEL);
    } else if (props == 0 && !is_last) || ALWAYS_SENTINEL.contains(&node.name) {
        out.extend_from_slice(&SENTINEL);
    }
    let end = out.len() as u32;
    out[start..start + 4].copy_from_slice(&end.to_le_bytes());
    out[start + 4..start + 8].copy_from_slice(&(props as u32).to_le_bytes());
    out[start + 8..start + 12].copy_from_slice(&(props_len as u32).to_le_bytes());
}

fn binary_prop(out: &mut Vec<u8>, prop: &Prop) {
    match prop {
        Prop::Bool(b) => out.extend_from_slice(&[b'C', u8::from(*b)]),
        Prop::I32(v) => {
            out.push(b'I');
            out.extend_from_slice(&v.to_le_bytes());
        }
        Prop::I64(v) => {
            out.push(b'L');
            out.extend_from_slice(&v.to_le_bytes());
        }
        Prop::F32(v) => {
            out.push(b'D');
            out.extend_from_slice(&f64::from(*v).to_le_bytes());
        }
        Prop::F64(v) => {
            out.push(b'D');
            out.extend_from_slice(&v.to_le_bytes());
        }
        Prop::Str(v) => {
            out.push(b'S');
            out.extend_from_slice(&(v.len() as u32).to_le_bytes());
            out.extend_from_slice(v.as_bytes());
        }
        Prop::I32s(v) => {
            let raw: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
            binary_array(out, b'i', v.len(), raw);
        }
        Prop::F32s(v) => {
            let raw: Vec<u8> = v.iter().flat_map(|x| f64::from(*x).to_le_bytes()).collect();
            binary_array(out, b'd', v.len(), raw);
        }
        Prop::F32Raw(v) => {
            let raw: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
            binary_array(out, b'f', v.len(), raw);
        }
        Prop::I64s(v) => {
            let raw: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
            binary_array(out, b'l', v.len(), raw);
        }
    }
}

fn binary_array(out: &mut Vec<u8>, kind: u8, count: usize, raw: Vec<u8>) {
    let (encoding, data) = if raw.len() >= COMPRESS_FROM {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        // Writing into a Vec cannot fail.
        let _ = z.write_all(&raw);
        (1u32, z.finish().unwrap_or_default())
    } else {
        (0u32, raw)
    };
    out.push(kind);
    out.extend_from_slice(&(count as u32).to_le_bytes());
    out.extend_from_slice(&encoding.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
}

// ---------------------------------------------------------------------------
// Math & helpers
// ---------------------------------------------------------------------------

/// Euler angles (degrees) for FBX `eEulerXYZ`: `R = Rz(z) * Ry(y) * Rx(x)`.
fn matrix_to_euler_xyz_deg(m: &[f32; 16]) -> [f64; 3] {
    euler_xyz_near(m, None)
}

/// [`matrix_to_euler_xyz_deg`] for animation keys: of the two Euler triples
/// that give the same rotation, each unwrapped by whole turns, pick the one
/// closest to `prev`, so linear key interpolation never spins a bone the
/// long way round. At gimbal lock `z` keeps `prev`'s value.
fn euler_xyz_near(m: &[f32; 16], prev: Option<[f64; 3]>) -> [f64; 3] {
    let at = |r: usize, c: usize| f64::from(m[c * 4 + r]);
    // atan2 keeps y exact near +-90 degrees, where asin loses precision.
    let sy = -at(2, 0);
    let cy = at(0, 0).hypot(at(1, 0));
    let y = sy.atan2(cy).to_degrees();
    let first = if cy > 1e-6 {
        [
            at(2, 1).atan2(at(2, 2)).to_degrees(),
            y,
            at(1, 0).atan2(at(0, 0)).to_degrees(),
        ]
    } else {
        // Gimbal lock: only x - z (y = +90) or x + z (y = -90) is defined.
        let phi = (-at(1, 2)).atan2(at(1, 1)).to_degrees();
        let z = prev.map_or(0.0, |p| p[2]);
        [if sy > 0.0 { phi + z } else { phi - z }, y, z]
    };
    let Some(prev) = prev else {
        return first;
    };
    let second = [first[0] + 180.0, 180.0 - first[1], first[2] + 180.0];
    let unwrap = |e: [f64; 3]| {
        let mut out = e;
        for (o, p) in out.iter_mut().zip(prev) {
            *o += 360.0 * ((p - *o) / 360.0).round();
        }
        out
    };
    let distance = |e: &[f64; 3]| e.iter().zip(prev).map(|(a, b)| (a - b).abs()).sum::<f64>();
    let (a, b) = (unwrap(first), unwrap(second));
    if distance(&b) < distance(&a) {
        b
    } else {
        a
    }
}

/// The tracks one take writes, one per bone (the first track wins), with
/// sparse keys baked to every frame (slerp, like the engine) so Unreal, which
/// samples each frame, never blends Euler angles between two far-apart keys;
/// plus the take's length in frames: its last key rounded up to a whole
/// frame, at least one frame and at least 1/30 s (Unreal's minimum length).
fn take_tracks<'a>(
    seq: &'a IrAnimSequence,
    skeleton: &IrSkeleton,
    rate: f64,
) -> Option<(usize, Vec<std::borrow::Cow<'a, IrBoneTrack>>)> {
    let mut seen = vec![false; skeleton.bone_count()];
    let tracks: Vec<&IrBoneTrack> = seq
        .tracks
        .iter()
        .filter(|t| t.bone < skeleton.bone_count() && !t.times.is_empty())
        .filter(|t| !std::mem::replace(&mut seen[t.bone], true))
        .collect();
    if tracks.is_empty() {
        return None;
    }
    let last = tracks
        .iter()
        .flat_map(|t| t.times.iter().copied())
        .fold(0.0f32, f32::max);
    let min_frames = (rate / 30.0 - 1e-6).ceil().max(1.0) as usize;
    let frames = ((f64::from(last) * rate - 1e-3).ceil().max(0.0) as usize).max(min_frames);
    let tracks = tracks
        .into_iter()
        .map(|t| match bake_track(t, rate, frames) {
            Some(b) => std::borrow::Cow::Owned(b),
            None => std::borrow::Cow::Borrowed(t),
        })
        .collect();
    Some((frames, tracks))
}

/// Local bone matrix (FBX space, cm) at each key of `track`; a missing
/// component keeps the bind value, and root bones get the upright tilt.
fn key_locals(
    track: &IrBoneTrack,
    skeleton: &IrSkeleton,
    upright: Option<[f32; 16]>,
    scale_to_cm: f32,
) -> Vec<[f32; 16]> {
    let bone = &skeleton.bones[track.bone];
    let pick = |n: usize, k: usize| k.min(n.saturating_sub(1));
    (0..track.times.len())
        .map(|k| {
            let t = track
                .translations
                .get(pick(track.translations.len(), k))
                .copied()
                .unwrap_or(bone.bind_translation);
            let q = track
                .rotations
                .get(pick(track.rotations.len(), k))
                .copied()
                .unwrap_or_else(|| super::bind_rotation(bone.bind_rotation));
            let local = compose(
                transform_position(&t, scale_to_cm),
                transform_rotation(q),
                [1.0, 1.0, 1.0],
            );
            match (bone.parent < 0, upright) {
                (true, Some(u)) => mat4_mul(u, local),
                _ => local,
            }
        })
        .collect()
}

fn apply(m: &[f32; 16], p: [f32; 3]) -> [f32; 3] {
    [0, 1, 2].map(|r| m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2])
}

/// FBX bone names, one per bone. Unreal refuses a file with two bones of one
/// name (names ignore case), so later repeats get `_2`, `_3`, ... Every file
/// of a character takes them from the same skeleton, so takes still match.
fn unique_bone_names(skeleton: &IrSkeleton) -> Vec<String> {
    let names: Vec<String> = skeleton
        .bones
        .iter()
        .map(|b| fbx_name(&b.name, "Bone"))
        .collect();
    // A suffix must not take a name some other bone already has.
    let mut taken: std::collections::HashSet<String> =
        names.iter().map(|n| n.to_lowercase()).collect();
    let mut seen = std::collections::HashSet::new();
    names
        .into_iter()
        .map(|name| {
            if seen.insert(name.to_lowercase()) {
                return name;
            }
            let mut n = 2;
            loop {
                let next = format!("{name}_{n}");
                if taken.insert(next.to_lowercase()) {
                    return next;
                }
                n += 1;
            }
        })
        .collect()
}

/// Names go inside `"Class::<name>"`; FBX has no escape for `"`, and the
/// binary form uses `\0\x01` as the name/class separator.
fn fbx_name(name: &str, fallback: &str) -> String {
    let n: String = name
        .chars()
        .map(|c| if c == '"' || c.is_control() { '_' } else { c })
        .collect();
    if n.is_empty() {
        fallback.to_string()
    } else {
        n
    }
}

fn join<T: std::fmt::Display>(data: &[T]) -> String {
    let mut buf = String::new();
    for (i, v) in data.iter().enumerate() {
        if i > 0 {
            buf.push(',');
        }
        let _ = write!(buf, "{v}");
    }
    buf
}

fn vert(mesh: &IrSkeletalMesh, idx: u32) -> Result<&crate::ir::IrVertex> {
    mesh.vertices
        .get(idx as usize)
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: format!(
                "mesh index {idx} out of range ({} vertices)",
                mesh.vertices.len()
            ),
        })
}

fn transform_scale(s: [f32; 3]) -> [f32; 3] {
    [s[0], s[2], s[1]]
}

/// Unreal (UU, Z-up, left-handed) -> FBX (cm, Y-up, right-handed): swap Y/Z.
fn transform_position(p: &[f32; 3], scale_to_cm: f32) -> [f32; 3] {
    [p[0], p[2], p[1]].map(|v| v * scale_to_cm)
}

fn transform_normal(n: &[f32; 3]) -> [f32; 3] {
    [n[0], n[2], n[1]]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{IrBone, IrInfluence, IrMeshSection, IrSkeleton, IrVertex};

    fn static_mesh() -> IrSkeletalMesh {
        let mut mesh = IrSkeletalMesh::new("Quad");
        // A unit quad: 4 vertices, 6 indices, one section.
        for (p, uv) in [
            ([0.0, 0.0, 0.0], [0.0, 0.0]),
            ([100.0, 0.0, 0.0], [1.0, 0.0]),
            ([100.0, 100.0, 0.0], [1.0, 1.0]),
            ([0.0, 100.0, 0.0], [0.0, 1.0]),
        ] {
            let mut v = IrVertex::new(p, uv);
            v.normal = [0.0, 0.0, 1.0];
            mesh.add_vertex(v);
        }
        mesh.indices = vec![0, 1, 2, 0, 2, 3];
        mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 6,
        });
        mesh.materials.push(crate::ir::IrMeshMaterial {
            poly_flags: 0,
            texture_ref: 0,
            skin_index: 0,
        });
        mesh
    }

    #[test]
    fn texture_v_runs_up_from_the_bottom_edge() {
        fn uv(nodes: &[Node]) -> Option<Vec<f32>> {
            nodes.iter().find_map(|n| match (n.name, n.props.first()) {
                ("UV", Some(Prop::F32s(v))) => Some(v.clone()),
                _ => uv(&n.children),
            })
        }
        let mut mesh = static_mesh();
        mesh.vertices[2].uv = [1.0, 0.25];
        // Corners 0, 1, 2, 0, 2, 3 with V 0, 0, 0.25, 0, 0.25, 1 from the top.
        assert_eq!(
            uv(&mesh_document(&mesh, 1.0).unwrap()).unwrap(),
            [0.0, 1.0, 1.0, 1.0, 1.0, 0.75, 0.0, 1.0, 1.0, 0.75, 0.0, 0.0]
        );
    }

    fn skinned_mesh() -> IrSkeletalMesh {
        let mut mesh = static_mesh();
        let mut skeleton = IrSkeleton::new();
        skeleton.add_bone(IrBone::new("root", -1));
        let mut child = IrBone::new("Bip01 L Thigh", 0);
        child.bind_translation = [10.0, 0.0, 50.0];
        skeleton.add_bone(child);
        mesh.skeleton = skeleton;
        mesh.vertices[0].influences = vec![IrInfluence {
            bone: 0,
            weight: 1.0,
        }];
        mesh.vertices[1].influences = vec![IrInfluence {
            bone: 1,
            weight: 1.0,
        }];
        mesh
    }

    /// The text between `a: ` and the next newline after `marker`.
    fn array_after<'a>(fbx: &'a str, marker: &str) -> &'a str {
        let at = fbx.find(marker).expect(marker);
        let rest = &fbx[at..];
        let a = rest.find("\ta: ").unwrap() + 4; // array rows are tab-indented `a: `
        rest[a..].lines().next().unwrap()
    }

    #[test]
    fn models_inherit_scale_in_parent_times_local_order() {
        let mut mesh = skinned_mesh();
        mesh.skeleton.bones[0].bind_scale = [2.0, 1.0, 1.0];
        let h = std::f32::consts::FRAC_1_SQRT_2;
        mesh.skeleton.bones[1].bind_rotation = [0.0, 0.0, h, h];
        let mut tip = IrBone::new("tip", 1);
        tip.bind_translation[0] = 10.0;
        mesh.skeleton.add_bone(tip);
        mesh.vertices[1].influences[0].bone = 2;
        let fbx = export_mesh(&mesh).unwrap();
        assert_eq!(
            fbx.matches("\"InheritType\", \"enum\", \"\", \"\",1\n")
                .count(),
            4
        );
        let tip = fbx.split_once("\"SubDeformer::tip\"").unwrap().1;
        let link: Vec<f32> = array_after(tip, "TransformLink")
            .split(',')
            .map(|x| x.parse().unwrap())
            .collect();
        assert!((link[12] - 20.0).abs() < 1e-5 && (link[14] - 10.0).abs() < 1e-5);
    }

    #[test]
    fn repeated_bone_names_are_made_unique_in_every_file() {
        let mut character = animated_character();
        let bones = character.skeleton.bone_count();
        for name in ["root", "ROOT", "root_2"] {
            character.skeleton.add_bone(IrBone::new(name, 0));
            character.mesh.vertices[0].influences.push(IrInfluence {
                bone: character.skeleton.bone_count() as u32 - 1,
                weight: 0.1,
            });
        }
        assert_eq!(bones, 2);
        let names = ["root", "Bip01 L Thigh", "root_3", "ROOT_4", "root_2"];
        assert_eq!(unique_bone_names(&character.skeleton), names);
        let mesh = export_character(&character, &[], false, FbxFormat::Ascii).unwrap();
        let take = export_animation(&character, &character.animations[0], FbxFormat::Ascii);
        for (file, kinds) in [
            (mesh, &["Model", "SubDeformer"][..]),
            (take.unwrap(), &["Model"][..]),
        ] {
            let text = String::from_utf8(file).unwrap();
            for name in &names[2..] {
                for kind in kinds {
                    assert!(
                        text.contains(&format!("\"{kind}::{name}\"")),
                        "{kind} {name}"
                    );
                }
            }
        }
    }

    #[test]
    fn standalone_mesh_uses_character_upright_tilt() {
        let mut character = animated_character();
        character.mesh.legacy_placement = Some(crate::ir::mesh::LegacyMeshPlacement {
            origin: [0.0; 3],
            rotation: [0, -16384, 16384],
            scale: [1.0; 3],
        });
        for format in [FbxFormat::Ascii, FbxFormat::Binary] {
            assert_eq!(
                export_mesh_as(&character.mesh, format).unwrap(),
                export_character(&character, &[], false, format).unwrap()
            );
        }
    }

    #[test]
    fn exports_static_mesh_fbx() {
        let mesh = static_mesh();
        let fbx = export_mesh(&mesh).expect("export");
        assert!(fbx.starts_with("; FBX 7.4.0 project file"));
        assert!(fbx.contains("\"Mesh\""));
        assert!(fbx.contains("PolygonVertexIndex"));
        assert!(fbx.contains("LayerElementNormal"));
        assert!(fbx.contains("LayerElementUV"));
        assert!(!fbx.contains("\"Skin\""));
        assert!(fbx.contains("\"Geometry::Quad\", \"Mesh\""));
        assert!(fbx.contains("Model::Quad"));
    }

    #[test]
    fn positions_stay_in_unreal_centimetres() {
        let fbx = export_mesh(&static_mesh()).expect("export");
        // (100, 100, 0) cm, Z-up -> (100, 0, 100) Y-up; UnitScaleFactor 1 = cm.
        assert_eq!(
            array_after(&fbx, "Vertices:"),
            "0,0,0,100,0,0,100,0,100,0,0,100"
        );
        assert!(fbx.contains("\"UnitScaleFactor\", \"double\", \"Number\", \"\",1\n"));
    }

    #[test]
    fn exports_skinned_mesh_with_bone_names_and_bind_pose() {
        let fbx = export_mesh(&skinned_mesh()).expect("export");
        assert!(fbx.contains("\"Model::root\", \"LimbNode\""));
        assert!(fbx.contains("\"Model::Bip01 L Thigh\", \"LimbNode\""));
        assert!(fbx.contains("\"SubDeformer::Bip01 L Thigh\", \"Cluster\""));
        assert!(fbx.contains("\"Pose::BindPose\", \"BindPose\""));
        assert!(fbx.contains("NbPoseNodes: 3"));
        assert!(fbx.contains("TypeFlags: \"Skeleton\""));
        // Child bone sits at (10, 50, 0) cm in FBX space (Y/Z swapped).
        assert!(fbx.contains("\"Lcl Translation\", \"\", \"A\",10,50,0\n"));
        let link = array_after(&fbx, "\"SubDeformer::Bip01 L Thigh\"");
        assert_eq!(link, "1", "the thigh moves vertex 1 only");
        let tl = fbx.rfind("TransformLink").unwrap();
        assert!(array_after(&fbx[tl..], "TransformLink").ends_with("10,50,0,1"));
        // `Transform` is the inverse bind matrix: Transform * TransformLink = I.
        let parse = |t: &str| -> [f32; 16] {
            let v: Vec<f32> = t.split(',').map(|x| x.parse().unwrap()).collect();
            v.try_into().unwrap()
        };
        let at = fbx.find("\"SubDeformer::Bip01 L Thigh\"").unwrap();
        let t = parse(array_after(&fbx[at..], "Transform:"));
        let l = parse(array_after(&fbx[at..], "TransformLink"));
        let product = mat4_mul(t, l);
        assert!(
            product
                .iter()
                .zip(IDENTITY)
                .all(|(a, b)| (a - b).abs() < 1e-5),
            "{product:?}"
        );
    }

    #[test]
    fn skin_links_point_the_right_way() {
        let fbx = export_mesh(&skinned_mesh()).expect("export");
        // ids: mesh 1, geometry 2, bones 3-4, attrs 5-6, skin 7, clusters 8-9.
        for line in [
            "C: \"OO\",7,2", // skin -> geometry
            "C: \"OO\",8,7", // cluster -> skin
            "C: \"OO\",3,8", // bone -> cluster
            "C: \"OO\",4,3", // child bone -> parent bone
            "C: \"OO\",5,3", // node attribute -> bone
        ] {
            assert!(fbx.contains(line), "missing {line}");
        }
        assert!(
            !fbx.contains("C: \"OO\",1,7"),
            "mesh model must not link to the skin"
        );
    }

    #[test]
    fn keeps_every_influence_and_merges_duplicates() {
        let mut mesh = skinned_mesh();
        let mut skeleton = IrSkeleton::new();
        for i in 0..6 {
            skeleton.add_bone(IrBone::new(format!("b{i}"), i - 1));
        }
        mesh.skeleton = skeleton;
        mesh.vertices[2].influences = [
            (0, 0.3),
            (1, 0.2),
            (2, 0.2),
            (3, 0.1),
            (4, 0.1),
            (5, 0.05),
            (5, 0.05),
        ]
        .iter()
        .map(|&(bone, weight)| IrInfluence { bone, weight })
        .collect();
        let fbx = export_mesh(&mesh).expect("export");
        // Six bones carry vertex 2; b5's two entries merge into one 0.1.
        for b in 0..6 {
            let idx = array_after(&fbx, &format!("\"SubDeformer::b{b}\""));
            assert!(
                idx.split(',').any(|i| i == "2"),
                "b{b} lost vertex 2: {idx}"
            );
        }
        let at = fbx.find("\"SubDeformer::b5\"").unwrap();
        assert_eq!(array_after(&fbx[at..], "Weights"), "0.1");
    }

    #[test]
    fn euler_xyz_rebuilds_the_rotation() {
        let euler_to_matrix = |e: [f64; 3]| {
            let [x, y, z] = e.map(f64::to_radians);
            let (sx, cx, sy, cy, sz, cz) = (x.sin(), x.cos(), y.sin(), y.cos(), z.sin(), z.cos());
            // Rz * Ry * Rx, row-major.
            [
                [cz * cy, cz * sy * sx - sz * cx, cz * sy * cx + sz * sx],
                [sz * cy, sz * sy * sx + cz * cx, sz * sy * cx - cz * sx],
                [-sy, cy * sx, cy * cx],
            ]
        };
        for q in [
            [0.0, 0.0, 0.0, 1.0],
            [0.3, -0.2, 0.5, 0.787_4],
            [
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
            ], // y = 90: gimbal lock
            [-0.6, 0.1, 0.2, 0.765_5],
        ] {
            let n = q.iter().map(|v: &f32| v * v).sum::<f32>().sqrt();
            let m = quat_to_matrix(q.map(|v| v / n));
            let back = euler_to_matrix(matrix_to_euler_xyz_deg(&m));
            for r in 0..3 {
                for c in 0..3 {
                    let want = f64::from(m[c * 4 + r]);
                    assert!(
                        (back[r][c] - want).abs() < 1e-5,
                        "{q:?} [{r}][{c}] {} vs {want}",
                        back[r][c]
                    );
                }
            }
        }
    }

    /// A node read back from binary FBX: name, flattened property text, children.
    #[derive(Debug, PartialEq)]
    struct Read {
        name: String,
        props: Vec<String>,
        children: Vec<Read>,
    }

    /// Minimal binary FBX 7.4 reader: checks every end offset and inflates arrays.
    fn read_binary(buf: &[u8]) -> Vec<Read> {
        fn u32_at(b: &[u8], at: usize) -> usize {
            u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize
        }
        fn node(b: &[u8], at: &mut usize) -> Option<Read> {
            let end = u32_at(b, *at);
            let count = u32_at(b, *at + 4);
            let props_len = u32_at(b, *at + 8);
            if end == 0 {
                *at += 13;
                return None;
            }
            let name_len = b[*at + 12] as usize;
            let name = String::from_utf8(b[*at + 13..*at + 13 + name_len].to_vec()).unwrap();
            *at += 13 + name_len;
            let props_start = *at;
            let mut props = Vec::new();
            for _ in 0..count {
                let kind = b[*at];
                *at += 1;
                let text = match kind {
                    b'C' => {
                        *at += 1;
                        (if b[*at - 1] != 0 { "T" } else { "F" }).to_string()
                    }
                    b'I' => {
                        *at += 4;
                        i32::from_le_bytes(b[*at - 4..*at].try_into().unwrap()).to_string()
                    }
                    b'L' => {
                        *at += 8;
                        i64::from_le_bytes(b[*at - 8..*at].try_into().unwrap()).to_string()
                    }
                    b'D' => {
                        *at += 8;
                        (f64::from_le_bytes(b[*at - 8..*at].try_into().unwrap()) as f32).to_string()
                    }
                    b'S' | b'R' => {
                        let n = u32_at(b, *at);
                        *at += 4 + n;
                        let v = String::from_utf8_lossy(&b[*at - n..*at]).into_owned();
                        match v.split_once("\0\x01") {
                            Some((name, class)) => format!("\"{class}::{name}\""),
                            None => format!("\"{v}\""),
                        }
                    }
                    b'i' | b'd' | b'f' | b'l' => {
                        let (n, enc, len) =
                            (u32_at(b, *at), u32_at(b, *at + 4), u32_at(b, *at + 8));
                        *at += 12 + len;
                        let raw = &b[*at - len..*at];
                        let data = if enc == 1 {
                            let mut v = Vec::new();
                            std::io::Read::read_to_end(
                                &mut flate2::read::ZlibDecoder::new(raw),
                                &mut v,
                            )
                            .unwrap();
                            v
                        } else {
                            raw.to_vec()
                        };
                        let vals: Vec<String> = if kind == b'i' {
                            data.chunks(4)
                                .map(|c| i32::from_le_bytes(c.try_into().unwrap()).to_string())
                                .collect()
                        } else if kind == b'f' {
                            data.chunks(4)
                                .map(|c| f32::from_le_bytes(c.try_into().unwrap()).to_string())
                                .collect()
                        } else if kind == b'l' {
                            data.chunks(8)
                                .map(|c| i64::from_le_bytes(c.try_into().unwrap()).to_string())
                                .collect()
                        } else {
                            data.chunks(8)
                                .map(|c| {
                                    (f64::from_le_bytes(c.try_into().unwrap()) as f32).to_string()
                                })
                                .collect()
                        };
                        assert_eq!(vals.len(), n);
                        vals.join(",")
                    }
                    other => panic!("unknown property type {other}"),
                };
                props.push(text);
            }
            assert_eq!(*at - props_start, props_len, "{name} property bytes");
            let mut children = Vec::new();
            while *at < end {
                if let Some(child) = node(b, at) {
                    children.push(child);
                }
            }
            assert_eq!(*at, end, "{name} end offset");
            Some(Read {
                name,
                props,
                children,
            })
        }
        assert!(buf.starts_with(HEAD_MAGIC));
        assert!(buf.ends_with(FOOT_MAGIC));
        let mut at = HEAD_MAGIC.len() + 4;
        let mut out = Vec::new();
        while let Some(n) = node(buf, &mut at) {
            out.push(n);
        }
        assert_eq!(
            &buf[at..at + 16],
            FOOT_ID,
            "footer follows the top-level null record"
        );
        out
    }

    /// The same view of an in-memory node, formatted like `read_binary`.
    fn as_read(n: &Node) -> Read {
        let props = n
            .props
            .iter()
            .map(|p| match p {
                Prop::Bool(b) => (if *b { "T" } else { "F" }).to_string(),
                Prop::I32(v) => v.to_string(),
                Prop::I64(v) => v.to_string(),
                Prop::F32(v) => v.to_string(),
                Prop::F64(v) => (*v as f32).to_string(),
                Prop::Str(v) => match v.split_once("\0\x01") {
                    Some((name, class)) => format!("\"{class}::{name}\""),
                    None => format!("\"{v}\""),
                },
                Prop::I32s(v) => join(v),
                Prop::F32s(v) | Prop::F32Raw(v) => join(v),
                Prop::I64s(v) => join(v),
            })
            .collect();
        Read {
            name: n.name.to_string(),
            props,
            children: n.children.iter().map(as_read).collect(),
        }
    }

    #[test]
    fn binary_round_trips_the_document() {
        for mesh in [static_mesh(), skinned_mesh()] {
            let doc = mesh_document(&mesh, 1.0).expect("doc");
            let back = read_binary(&export_mesh_as(&mesh, FbxFormat::Binary).expect("binary"));
            let names: Vec<&str> = back.iter().map(|n| n.name.as_str()).collect();
            assert_eq!(
                &names[..4],
                ["FBXHeaderExtension", "FileId", "CreationTime", "Creator"]
            );
            let rest: Vec<Read> = doc.iter().skip(1).map(as_read).collect();
            assert_eq!(back[4..], rest[..], "binary body matches the node tree");
        }
    }

    #[test]
    fn binary_keeps_every_weight() {
        let mut mesh = skinned_mesh();
        mesh.vertices[2].influences = (0..2)
            .map(|bone| IrInfluence { bone, weight: 0.5 })
            .collect();
        let back = read_binary(&export_mesh_as(&mesh, FbxFormat::Binary).expect("binary"));
        let objects = back.iter().find(|n| n.name == "Objects").unwrap();
        let thigh = objects
            .children
            .iter()
            .find(|n| {
                n.props
                    .get(1)
                    .is_some_and(|p| p == "\"SubDeformer::Bip01 L Thigh\"")
            })
            .expect("thigh cluster");
        let field = |name: &str| {
            &thigh
                .children
                .iter()
                .find(|c| c.name == name)
                .unwrap()
                .props[0]
        };
        assert_eq!(field("Indexes"), "1,2");
        assert_eq!(field("Weights"), "1,0.5");
    }

    fn animated_character() -> IrCharacter {
        let mesh = skinned_mesh();
        let mut character = IrCharacter::new("Hero");
        character.skeleton = mesh.skeleton.clone();
        character.mesh = mesh;
        let mut walk = crate::ir::IrAnimSequence::new("Walk");
        // 30 fps, keys on frames 0 and 1: nothing is baked.
        walk.rate = 30.0;
        let mut thigh = crate::ir::IrBoneTrack::new(1);
        thigh.times = vec![0.0, 1.0 / 30.0];
        let half = std::f32::consts::FRAC_1_SQRT_2;
        // Unreal-space quaternions: identity, then 90 degrees about Unreal Z.
        thigh.rotations = vec![[0.0, 0.0, 0.0, 1.0], [0.0, 0.0, half, half]];
        walk.tracks.push(thigh);
        let mut root = crate::ir::IrBoneTrack::new(0);
        root.times = vec![0.0, 1.0 / 30.0];
        root.rotations = vec![[0.0, 0.0, 0.0, 1.0]; 2];
        root.translations = vec![[0.0, 0.0, 0.0], [0.0, 0.0, 20.0]];
        walk.tracks.push(root);
        character.animations.push(walk);
        // Same name twice: the second take is renamed, not merged.
        let mut copy = character.animations[0].clone();
        copy.tracks.truncate(1);
        character.animations.push(copy);
        character
    }

    fn animated_ascii() -> String {
        String::from_utf8(
            export_character(&animated_character(), &[], true, FbxFormat::Ascii).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn animation_files_and_embedded_takes_share_bind_and_key_units() {
        let mut character = animated_character();
        character.mesh.meters_per_uu = 0.02;
        for (mode, bind, keys) in [
            (ExportScaleMode::Physical, "20,100,0", "0,40"),
            (ExportScaleMode::RawUu, "10,50,0", "0,20"),
        ] {
            for bytes in [
                export_character_with_scale(&character, &[], true, FbxFormat::Ascii, mode).unwrap(),
                export_animation_with_scale(
                    &character,
                    &character.animations[0],
                    FbxFormat::Ascii,
                    mode,
                )
                .unwrap(),
            ] {
                let text = String::from_utf8(bytes).unwrap();
                assert!(text.contains(&format!(r#""Lcl Translation", "", "A",{bind}"#)));
                let start = text.find("AnimCurveNode::T").unwrap();
                let y = text[start..]
                    .match_indices("KeyValueFloat")
                    .nth(1)
                    .unwrap()
                    .0;
                assert_eq!(array_after(&text[start + y..], "KeyValueFloat"), keys);
            }
        }
    }

    #[test]
    fn writes_one_take_per_animation() {
        let fbx = animated_ascii();
        assert!(fbx.contains("\"AnimStack::Walk\", \"\""));
        assert!(fbx.contains("\"AnimStack::Walk_2\", \"\""));
        assert_eq!(fbx.matches("\"AnimLayer::BaseLayer\"").count(), 2);
        // Walk: thigh R + root T + root R; Walk_2: thigh R.
        assert_eq!(fbx.matches("\"AnimCurveNode::R\"").count(), 3);
        assert_eq!(fbx.matches("\"AnimCurveNode::T\"").count(), 1);
        assert_eq!(fbx.matches("\"AnimCurve::\"").count(), 12);
        assert!(fbx.contains("\"LocalStop\", \"KTime\", \"Time\", \"\",1539538600\n"));
        assert!(fbx.contains(", \"Lcl Rotation\"\n"));
        assert!(fbx.contains(", \"Lcl Translation\"\n"));
        assert!(fbx.contains("\"TimeMode\", \"enum\", \"\", \"\",6\n"));
        // Root moves 20 cm up Unreal Z = FBX Y; keys at 0 and 0.5 s.
        let t = fbx.find("\"AnimCurveNode::T\"").unwrap();
        let values: Vec<&str> = (1..=3)
            .map(|k| {
                let at = fbx[t..]
                    .match_indices("KeyValueFloat")
                    .nth(k - 1)
                    .unwrap()
                    .0;
                array_after(&fbx[t + at..], "KeyValueFloat")
            })
            .collect();
        assert_eq!(values, ["0,0", "0,20", "0,0"]);
        assert_eq!(array_after(&fbx[t..], "KeyTime"), "0,1539538600");
    }

    #[test]
    fn bind_scale_preserves_bone_euler_angles() {
        let mut mesh = skinned_mesh();
        let angle = std::f32::consts::FRAC_PI_8;
        mesh.skeleton.bones[1].bind_rotation = [angle.sin(), 0.0, 0.0, angle.cos()];
        let unscaled = export_mesh(&mesh).unwrap();
        mesh.skeleton.bones[1].bind_scale = [1.0, 2.0, 0.5];
        let scaled = export_mesh(&mesh).unwrap();
        assert!(scaled.contains("\"Lcl Scaling\", \"\", \"A\",1,0.5,2\n"));
        let rotations = |text: &str| {
            text.lines()
                .filter(|l| l.contains("\"Lcl Rotation\""))
                .collect::<String>()
        };
        assert_eq!(rotations(&scaled), rotations(&unscaled));
        let global = bind_globals(&mesh.skeleton, None, 1.0).unwrap()[1];
        for (col, scale) in [1.0, 0.5, 2.0].into_iter().enumerate() {
            let length = global[col * 4..col * 4 + 3]
                .iter()
                .map(|v| v * v)
                .sum::<f32>()
                .sqrt();
            assert!((length - scale).abs() < 1e-5);
        }
    }

    #[test]
    fn squash_and_stretch_bakes_and_exports_scale_curves() {
        let mut character = animated_character();
        let track = &mut character.animations[0].tracks[0];
        let angle = std::f32::consts::FRAC_PI_8;
        track.rotations[1] = [angle.sin(), 0.0, 0.0, angle.cos()];
        track.scales = vec![[1.0; 3], [1.0, 2.0, 0.5]];
        let baked = bake_track(track, 60.0, 2).unwrap();
        assert_eq!(baked.scales[1], [1.0, 1.5, 0.75]);
        let fbx =
            String::from_utf8(export_character(&character, &[], true, FbxFormat::Ascii).unwrap())
                .unwrap();
        assert!(fbx.contains(", \"Lcl Scaling\"\n"));
        let rotation = &fbx[fbx.find("\"AnimCurveNode::R\"").unwrap()..];
        let x = array_after(rotation, "KeyValueFloat")
            .split_once(',')
            .unwrap()
            .1
            .parse::<f32>()
            .unwrap();
        assert!((x - -45.0).abs() < 1e-4);
        let curves = &fbx[fbx.find("\"AnimCurveNode::S\"").unwrap()..];
        let values: Vec<_> = curves
            .match_indices("KeyValueFloat")
            .take(3)
            .map(|(i, _)| array_after(&curves[i..], "KeyValueFloat"))
            .collect();
        assert_eq!(values, ["1,1", "1,0.5", "1,2"]);
    }

    #[test]
    fn animation_rotation_uses_the_bind_pose_math() {
        // Thigh key 1: +90 degrees about Unreal Z becomes -90 degrees about FBX Y.
        let fbx = animated_ascii();
        let r = fbx.find("\"AnimCurveNode::R\"").unwrap();
        let at = fbx[r..].match_indices("KeyValueFloat").nth(1).unwrap().0;
        let ys: Vec<f32> = array_after(&fbx[r + at..], "KeyValueFloat")
            .split(',')
            .map(|v| v.parse().unwrap())
            .collect();
        assert!(ys[0].abs() < 1e-4 && (ys[1] + 90.0).abs() < 1e-3, "{ys:?}");
    }

    #[test]
    fn binary_round_trips_animation_takes() {
        let bytes = export_character(&animated_character(), &[], true, FbxFormat::Binary).unwrap();
        let back = read_binary(&bytes);
        let objects = back.iter().find(|n| n.name == "Objects").unwrap();
        let stacks = objects
            .children
            .iter()
            .filter(|n| n.name == "AnimationStack");
        assert_eq!(stacks.count(), 2);
        let curve = objects
            .children
            .iter()
            .find(|n| n.name == "AnimationCurve")
            .unwrap();
        let field = |name: &str| {
            &curve
                .children
                .iter()
                .find(|c| c.name == name)
                .unwrap()
                .props[0]
        };
        assert_eq!(field("KeyTime"), "0,1539538600");
        assert_eq!(field("KeyAttrRefCount"), "2");
    }

    #[test]
    fn euler_keys_stay_continuous() {
        // A turn and a half about each axis in 20 degree steps: no key may
        // jump more than one step, and every key rebuilds its rotation.
        for axis in 0..3 {
            let mut prev = None;
            for step in 0..=27 {
                let half = (step as f32 * 20.0).to_radians() / 2.0;
                let mut q = [0.0, 0.0, 0.0, half.cos()];
                q[axis] = half.sin();
                let e = euler_xyz_near(&quat_to_matrix(q), prev);
                if let Some(p) = prev {
                    let jump = e
                        .iter()
                        .zip(p)
                        .map(|(a, b)| (a - b).abs())
                        .fold(0.0, f64::max);
                    assert!(jump < 20.5, "axis {axis} step {step}: {p:?} -> {e:?}");
                }
                let [x, y, z] = e.map(f64::to_radians);
                let rz = [
                    [z.cos(), -z.sin(), 0.0],
                    [z.sin(), z.cos(), 0.0],
                    [0.0, 0.0, 1.0],
                ];
                let ry = [
                    [y.cos(), 0.0, y.sin()],
                    [0.0, 1.0, 0.0],
                    [-y.sin(), 0.0, y.cos()],
                ];
                let rx = [
                    [1.0, 0.0, 0.0],
                    [0.0, x.cos(), -x.sin()],
                    [0.0, x.sin(), x.cos()],
                ];
                let mul = |a: [[f64; 3]; 3], b: [[f64; 3]; 3]| {
                    let mut o = [[0.0; 3]; 3];
                    for r in 0..3 {
                        for c in 0..3 {
                            o[r][c] = (0..3).map(|k| a[r][k] * b[k][c]).sum();
                        }
                    }
                    o
                };
                let back = mul(mul(rz, ry), rx);
                let m = quat_to_matrix(q);
                for r in 0..3 {
                    for c in 0..3 {
                        assert!((back[r][c] - f64::from(m[c * 4 + r])).abs() < 1e-5);
                    }
                }
                prev = Some(e);
            }
        }
    }

    #[test]
    fn animation_file_has_skeleton_and_one_take_at_its_own_rate() {
        let mut character = animated_character();
        // Keys every 1/20 s although the sequence says 12 fps (UE2 TrackTime
        // scaling can do this): the keys rule, and 60 is the lowest standard
        // rate 20 divides.
        let seq = &mut character.animations[0];
        seq.rate = 12.0;
        seq.tracks[0].times = vec![0.0, 0.05, 0.1];
        seq.tracks[0].rotations = vec![[0.0, 0.0, 0.0, 1.0]; 3];
        let fbx = String::from_utf8(
            export_animation(&character, &character.animations[0], FbxFormat::Ascii).unwrap(),
        )
        .unwrap();
        assert!(!fbx.contains("\"Geometry::"));
        assert!(!fbx.contains("\"Skin\""));
        assert!(fbx.contains("\"Model::Bip01 L Thigh\", \"LimbNode\""));
        assert!(fbx.contains("NbPoseNodes: 2"));
        assert_eq!(fbx.matches("\"AnimationStack\"").count(), 1);
        assert!(fbx.contains("\"TimeMode\", \"enum\", \"\", \"\",3\n"));
        assert!(fbx.contains("\"CustomFrameRate\", \"double\", \"Number\", \"\",60\n"));
    }

    #[test]
    fn sparse_keys_are_baked_to_every_frame_with_slerp() {
        let mut t = crate::ir::IrBoneTrack::new(0);
        t.times = vec![0.0, 0.1];
        let h = std::f32::consts::FRAC_1_SQRT_2;
        t.rotations = vec![[0.0, 0.0, 0.0, 1.0], [0.0, 0.0, h, h]];
        t.translations = vec![[0.0, 0.0, 0.0], [10.0, 0.0, 0.0]];
        let b = bake_track(&t, 30.0, 3).unwrap();
        assert_eq!(b.times.len(), 4);
        assert!((b.translations[1][0] - 10.0 / 3.0).abs() < 1e-4);
        // A third of a 90 degree turn is 30 degrees about Z.
        let half = 15f32.to_radians();
        assert!((b.rotations[1][2] - half.sin()).abs() < 1e-5);
        assert!((b.rotations[1][3] - half.cos()).abs() < 1e-5);
        // Already one key per frame: left alone.
        t.times = vec![0.0, 1.0 / 30.0];
        assert!(bake_track(&t, 30.0, 1).is_none());
    }

    #[test]
    fn document_rate_is_a_standard_rate_every_take_divides() {
        let take = |rate: f32| {
            let mut seq = crate::ir::IrAnimSequence::new("A");
            seq.rate = rate;
            let mut t = crate::ir::IrBoneTrack::new(0);
            t.times = (0..3).map(|k| k as f32 / rate).collect();
            seq.tracks.push(t);
            seq
        };
        assert_eq!(
            document_rate(&[take(15.0), take(30.0), take(7.5)]),
            (30.0, 6)
        );
        assert_eq!(document_rate(&[take(20.0), take(15.0)]), (60.0, 3));
        // 51 fits no standard rate: the rate most takes fit wins.
        assert_eq!(
            document_rate(&[take(51.0), take(15.0), take(45.0)]),
            (30.0, 6)
        );
        // Alone, it keeps its own rate in custom mode.
        assert_eq!(document_rate(&[take(51.0)]), (51.0, 14));
        assert_eq!(unreal_import_frame_rate(&take(51.0)), Some(51.0));
        assert_eq!(unreal_import_frame_rate(&take(15.0)), None);
        assert_eq!(document_rate(&[]), (30.0, 6));
        // Single-key takes do not vote.
        let mut still = take(1.875);
        still.tracks[0].times.truncate(1);
        assert_eq!(document_rate(&[take(15.0), still]), (30.0, 6));
    }

    #[test]
    fn sparse_keys_keep_their_peak_at_48_fps() {
        let character = animated_character();
        let mut seq = IrAnimSequence::new("Peak");
        let mut track = IrBoneTrack::new(0);
        track.times = vec![0.0, 2.0 / 48.0, 5.0 / 48.0];
        track.translations = vec![[0.0; 3], [10.0, 0.0, 0.0], [0.0; 3]];
        seq.tracks.push(track);
        assert_eq!(document_rate(std::slice::from_ref(&seq)), (48.0, 5));
        let bytes = export_animation(&character, &seq, FbxFormat::Ascii).unwrap();
        let fbx = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(
            array_after(fbx, "KeyValueFloat").split(',').nth(2),
            Some("10")
        );
    }

    #[test]
    fn sample_rate_prefers_the_sequence_rate_when_keys_fit() {
        let mut seq = crate::ir::IrAnimSequence::new("A");
        seq.rate = 15.0;
        let mut t = crate::ir::IrBoneTrack::new(0);
        t.times = (0..5).map(|k| k as f32 / 15.0).collect();
        seq.tracks.push(t);
        assert_eq!(sample_rate(&seq), 15.0);
        // Keys at 1/45 s do not fit 15 fps: the key spacing wins.
        seq.tracks[0].times = (0..5).map(|k| k as f32 / 45.0).collect();
        assert_eq!(sample_rate(&seq), 45.0);
        // One static key: any rate fits, keep the authored one.
        seq.tracks[0].times = vec![0.0];
        assert_eq!(sample_rate(&seq), 15.0);
    }

    #[test]
    fn single_key_take_lasts_one_frame() {
        let mut character = animated_character();
        let seq = &mut character.animations[1];
        seq.rate = 30.0;
        seq.tracks[0].times = vec![0.0];
        seq.tracks[0].rotations.truncate(1);
        let fbx = String::from_utf8(
            export_animation(&character, &character.animations[1], FbxFormat::Ascii).unwrap(),
        )
        .unwrap();
        // 1/30 s in KTime.
        assert!(
            fbx.contains("\"LocalStop\", \"KTime\", \"Time\", \"\",1539538600\n"),
            "{fbx}"
        );
    }

    #[test]
    fn polygon_indices_negate_last_vertex() {
        let mesh = static_mesh();
        let fbx = export_mesh(&mesh).expect("export");
        // Triangle 0: last index 2 -> -(2+1) = -3; triangle 1: 3 -> -4.
        assert!(fbx.contains("a: 0,1,-3,0,2,-4"));
    }
}
