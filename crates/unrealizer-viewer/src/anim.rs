// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Skeletal animation playback: sample IR keyframe tracks and CPU-skin the
//! mesh. Standard IR bind poses and animation tracks use unconjugated local
//! Hamilton quaternions for every bone.

use eframe::egui;
use glam::{Mat4, Quat, Vec3};
use unrealizer_core::ir::{IrAnimSequence, IrSkeletalMesh, IrSkeleton};

#[derive(Debug, Clone, PartialEq)]
struct Track {
    rot_times: Vec<f32>,
    rotations: Vec<Quat>,
    rot_step: bool,
    trans_times: Vec<f32>,
    translations: Vec<Vec3>,
    trans_step: bool,
    scale_times: Vec<f32>,
    pub scales: Vec<Vec3>,
    scale_step: bool,
}

/// Raw track inputs supplied by loaders (separate channel clocks
/// and optional STEP interpolation flags).
#[derive(Debug, Clone, Default)]
pub struct RawTrack {
    pub rot_times: Vec<f32>,
    pub rotations: Vec<Quat>,
    pub rot_step: bool,
    pub trans_times: Vec<f32>,
    pub translations: Vec<Vec3>,
    pub trans_step: bool,
    pub scale_times: Vec<f32>,
    /// Unitless scale keys in Unreal axis order.
    pub scales: Vec<Vec3>,
    pub scale_step: bool,
}

/// One animation, keys already converted to viewer conventions.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewAnimation {
    pub name: String,
    pub duration: f32,
    pub frame_count: i32,
    tracks: Vec<Option<Track>>,
    /// A vertex-animation sequence (UE1 meshes): a run of mesh frames
    /// instead of bone tracks.
    morph: Option<MorphRun>,
}

/// The mesh frames one vertex-animation sequence plays.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MorphRun {
    start_frame: usize,
    num_frames: usize,
    /// Frames per second.
    rate: f32,
}

/// Playback rate for a vertex-animation sequence that stores none.
const DEFAULT_MORPH_RATE: f32 = 15.0;

/// Every frame of a vertex-animated mesh, and what is needed to rebuild
/// smooth normals for a frame.
#[derive(Debug, Clone, PartialEq)]
struct MorphFrames {
    /// `deltas[f - 1]` moves the bind frame to mesh frame `f`.
    deltas: Vec<Vec<[f32; 3]>>,
    indices: Vec<u32>,
    /// Per render vertex: its group of vertices that share a bind position
    /// (and so one smooth normal).
    weld: Vec<u32>,
    /// Whether a triangle's outward normal is `(c - a) x (b - a)`.
    flipped: bool,
}

impl MorphFrames {
    fn from_ir(mesh: &IrSkeletalMesh) -> Self {
        // A reader that leaves the default normal gets flat shading from
        // `ViewMesh::repair_normals`; keep a posed frame looking the same.
        let flat = mesh.vertices.iter().all(|v| v.normal == [0.0, 0.0, 1.0]);
        let mut groups: std::collections::HashMap<[u32; 3], u32> = Default::default();
        let weld: Vec<u32> = mesh
            .vertices
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let next = groups.len() as u32;
                let key = if flat {
                    [i as u32, 0, 0]
                } else {
                    v.position.map(f32::to_bits)
                };
                *groups.entry(key).or_insert(next)
            })
            .collect();
        // Match the winding to the reader's own bind-frame normals.
        let mut agreement = 0.0f32;
        for tri in mesh.indices.as_chunks::<3>().0 {
            let [a, b, c] = (*tri).map(|i| mesh.vertices.get(i as usize));
            if let (Some(a), Some(b), Some(c)) = (a, b, c) {
                let (pa, pb, pc) = (
                    Vec3::from(a.position),
                    Vec3::from(b.position),
                    Vec3::from(c.position),
                );
                agreement += (pb - pa).cross(pc - pa).dot(Vec3::from(a.normal));
            }
        }
        MorphFrames {
            deltas: mesh
                .morph_targets
                .iter()
                .map(|t| t.position_deltas.clone())
                .collect(),
            indices: mesh.indices.clone(),
            weld,
            flipped: !flat && agreement < 0.0,
        }
    }

    /// The bind frame moved to `run` at `time` seconds, blending the two
    /// nearest frames; holds the last frame after the end.
    fn pose(
        &self,
        run: MorphRun,
        time: f32,
        positions: &[[f32; 3]],
        normals: &[[f32; 3]],
    ) -> (Vec<[f32; 3]>, Vec<[f32; 3]>) {
        let last = run.num_frames.saturating_sub(1) as f32;
        let at = (time * run.rate).clamp(0.0, last);
        let first = at.floor() as usize;
        let blend = at - first as f32;
        let frame = |f: usize| {
            (run.start_frame + f.min(last as usize))
                .checked_sub(1)
                .and_then(|i| self.deltas.get(i))
        };
        let (from, to) = (frame(first), frame(first + 1));
        let delta = |frame: Option<&Vec<[f32; 3]>>, i: usize| {
            frame
                .and_then(|d| d.get(i))
                .map_or(Vec3::ZERO, |d| Vec3::from(*d))
        };
        let out_p: Vec<[f32; 3]> = positions
            .iter()
            .enumerate()
            .map(|(i, p)| (Vec3::from(*p) + delta(from, i).lerp(delta(to, i), blend)).to_array())
            .collect();

        let mut acc = vec![Vec3::ZERO; self.weld.iter().max().map_or(0, |m| *m as usize + 1)];
        for tri in self.indices.as_chunks::<3>().0 {
            let [a, b, c] = (*tri).map(|i| i as usize);
            if a.max(b).max(c) >= out_p.len().min(self.weld.len()) {
                continue;
            }
            let (pa, pb, pc) = (
                Vec3::from(out_p[a]),
                Vec3::from(out_p[b]),
                Vec3::from(out_p[c]),
            );
            let n = (pb - pa).cross(pc - pa) * if self.flipped { -1.0 } else { 1.0 };
            for v in [a, b, c] {
                acc[self.weld[v] as usize] += n;
            }
        }
        let out_n = (0..out_p.len())
            .map(|i| {
                let bind = Vec3::from(normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]));
                self.weld
                    .get(i)
                    .map_or(bind, |g| acc[*g as usize].normalize_or(bind))
                    .to_array()
            })
            .collect();
        (out_p, out_n)
    }
}

/// Everything needed to pose and skin a mesh.
#[derive(Debug, Clone, PartialEq)]
pub struct Skin {
    parents: Vec<Option<usize>>,
    bind_local: Vec<(Vec3, Quat, Vec3)>,
    inverse_bind: Vec<Mat4>,
    /// Per vertex: up to 8 `(bone, weight)` pairs.
    influences: Vec<Vec<(usize, f32)>>,
    pub animations: Vec<ViewAnimation>,
    /// Vertex-animation frames (UE1 meshes), played by the animations that
    /// carry a frame run.
    morph: Option<MorphFrames>,
    /// True when bind/inverse-bind/animations live in glTF meters/Y-up space.
    gltf_space: bool,
    /// Model-space placement put in front of the skeleton (UE2 `RotOrigin`
    /// tilt); the mesh's bind positions are already placed with it.
    base: Mat4,
    /// UE1/UE2 `MeshScale` (uniform part): how big the game draws the mesh.
    /// Stand-alone views leave it out; scenes placed in a map use it.
    pub game_scale: f32,
}

/// One animation in a layered pose ([`Skin::pose_layers`]).
#[derive(Clone, Copy)]
pub struct AnimLayer<'a> {
    pub anim: &'a ViewAnimation,
    pub time: f32,
    /// 0..1: how much this layer replaces what is under it.
    pub weight: f32,
    /// Bones this layer touches (from [`Skin::bone_mask`]); `None` = all.
    pub mask: Option<&'a [bool]>,
}

/// A posed mesh: skinned vertices plus bone positions.
#[derive(Debug, Clone, PartialEq)]
pub struct Pose {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub bones: Vec<Vec3>,
}

impl Pose {
    pub(crate) fn bounds(&self, transform: Mat4) -> Option<(Vec3, Vec3)> {
        let mut points = self
            .positions
            .iter()
            .map(|p| transform.transform_point3(Vec3::from(*p)));
        let first = points.next()?;
        Some(points.fold((first, first), |(lo, hi), p| (lo.min(p), hi.max(p))))
    }
}

/// A glTF subject can start well outside the unskinned mesh bounds.
pub(crate) fn gltf_pose_bounds(scene: &crate::scene::Scene) -> Option<(Vec3, Vec3)> {
    let mut subjects = scene.models().iter().filter(|m| m.visible && !m.backdrop);
    let model = subjects.next()?;
    let pose = model.pose.as_ref()?;
    if subjects.next().is_some() || !model.mesh.skin.as_ref()?.has_gltf_rest_transform() {
        return None;
    }
    pose.bounds(model.transform)
}

fn ir_quat(q: [f32; 4]) -> Quat {
    Quat::from_xyzw(q[0], q[1], q[2], q[3]).normalize()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GltfMorphTarget {
    pub node_index: usize,
    pub mesh_index: usize,
    pub prim_index: usize,
}

/// The exporter writes one mesh with shared targets and a run of consecutive frames.
pub(crate) fn load_gltf_morphs(
    out: &mut crate::scene::ViewMesh,
    doc: &gltf::Document,
    buffers: &[gltf::buffer::Data],
    target: GltfMorphTarget,
    skeletal_anim_indices: &[usize],
) -> Option<()> {
    use gltf::animation::{util::ReadOutputs, Interpolation};
    let skin = std::sync::Arc::get_mut(out.skin.as_mut()?)?;
    let node = doc.nodes().find(|n| n.index() == target.node_index)?;
    let mesh = node.mesh().filter(|m| m.index() == target.mesh_index)?;
    let prim = mesh.primitives().find(|p| p.index() == target.prim_index)?;
    if prim.morph_targets().count() == 0
        || !prim
            .get(&gltf::Semantic::Positions)
            .is_some_and(|a| a.count() == out.positions.len())
    {
        return None;
    }
    let count = prim.morph_targets().count();
    let buffer = |b: gltf::Buffer| buffers.get(b.index()).map(|d| d.0.as_slice());
    let read_run = |(ai, anim): (usize, gltf::Animation)| {
        let mut weights_ch = anim.channels().filter(|ch| {
            ch.target().node().index() == node.index()
                && ch.target().property() == gltf::animation::Property::MorphTargetWeights
        });
        let ch = weights_ch.next()?;
        if weights_ch.next().is_some() || ch.sampler().interpolation() != Interpolation::Linear {
            return None;
        }
        let reader = ch.reader(buffer);
        let ReadOutputs::MorphTargetWeights(w) = reader.read_outputs()? else {
            return None;
        };
        let times = reader.read_inputs()?;
        let num_frames = times.len();
        let weights = w.into_f32();
        if num_frames == 0 || num_frames.checked_mul(count)? != weights.len() {
            return None;
        }
        let rate = times.clone().nth(1).map_or(DEFAULT_MORPH_RATE, f32::recip);
        let on_clock = |(k, t): (usize, f32)| (t * rate - k as f32).abs() <= 0.001;
        if rate <= 0.0 || !times.enumerate().all(on_clock) {
            return None;
        }
        // Frame zero is the base mesh. Each later frame enables just target f - 1.
        let first = weights.clone().take(count).position(|w| w == 1.0);
        let start_frame = first.map_or(0, |i| i + 1);
        if start_frame + num_frames - 1 > count
            || !weights.enumerate().all(|(i, w)| {
                let active = start_frame + i / count == i % count + 1;
                w == if active { 1.0 } else { 0.0 }
            })
        {
            return None;
        }
        Some((
            ai,
            ViewAnimation {
                name: anim
                    .name()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("Anim {ai}")),
                duration: num_frames as f32 / rate,
                frame_count: num_frames.try_into().ok()?,
                tracks: vec![],
                morph: Some(MorphRun {
                    start_frame,
                    num_frames,
                    rate,
                }),
            },
        ))
    };
    let mut runs = doc.animations().enumerate().filter_map(read_run).peekable();
    runs.peek()?;
    let to_unreal = |p| {
        let v = skin.base.transform_vector3(Vec3::from(p));
        (Vec3::new(v.x, v.z, v.y) * 100.0).to_array()
    };
    let mut deltas = Vec::new();
    for (positions, _, _) in prim.reader(buffer).read_morph_targets() {
        let positions = positions?;
        if positions.len() != out.positions.len() {
            return None;
        }
        deltas.push(positions.map(to_unreal).collect());
    }
    skin.morph = Some(MorphFrames {
        deltas,
        indices: out.indices.clone(),
        weld: (0..out.positions.len() as u32).collect(),
        flipped: true,
    });
    out.morph_target_count = count;
    for (ai, run) in runs {
        if let Some(pos) = skeletal_anim_indices.iter().position(|&idx| idx == ai) {
            if let Some(existing) = skin.animations.get_mut(pos) {
                if existing.morph.is_none() {
                    existing.morph = run.morph;
                    existing.duration = existing.duration.max(run.duration);
                    existing.frame_count = existing.frame_count.max(run.frame_count);
                    continue;
                }
            }
        }
        out.animation_names.push(run.name.clone());
        skin.animations.push(run);
    }
    Some(())
}

impl Skin {
    /// `None` when the mesh has no skeleton or no skinned vertices.
    pub fn from_ir(
        mesh: &IrSkeletalMesh,
        skeleton: &IrSkeleton,
        anims: &[IrAnimSequence],
    ) -> Option<Self> {
        let n = skeleton.bones.len();
        if n == 0 || mesh.vertices.iter().all(|v| v.influences.is_empty()) {
            return None;
        }
        let parents: Vec<Option<usize>> = skeleton
            .bones
            .iter()
            .enumerate()
            .map(|(i, b)| usize::try_from(b.parent).ok().filter(|&p| p < i))
            .collect();
        let bind_local: Vec<(Vec3, Quat, Vec3)> = skeleton
            .bones
            .iter()
            .map(|b| {
                (
                    Vec3::from(b.bind_translation),
                    ir_quat(b.bind_rotation),
                    Vec3::from(b.bind_scale),
                )
            })
            .collect();
        let mut skin = Skin {
            parents,
            bind_local,
            inverse_bind: Vec::new(),
            influences: mesh
                .vertices
                .iter()
                .map(|v| {
                    v.influences
                        .iter()
                        .filter(|i| (i.bone as usize) < n && i.weight > 0.0)
                        .map(|i| (i.bone as usize, i.weight))
                        .collect()
                })
                .collect(),
            animations: Vec::new(),
            morph: None,
            gltf_space: false,
            base: Mat4::IDENTITY,
            game_scale: mesh
                .legacy_placement
                .map(|p| (p.scale[0].abs() + p.scale[1].abs() + p.scale[2].abs()) / 3.0)
                .filter(|s| s.is_finite() && *s > 1e-4)
                .unwrap_or(1.0),
        };
        skin.inverse_bind = skin
            .globals(&skin.bind_local)
            .iter()
            .map(|m| m.inverse())
            .collect();
        skin.animations = anims
            .iter()
            .filter(|a| !a.tracks.is_empty())
            .map(|a| ViewAnimation::from_ir(a, n))
            .collect();
        // UE1 vertex animation: each named sequence plays a run of frames.
        let frames = mesh.morph_targets.len() + 1;
        let sequences = mesh
            .morph_sequences
            .iter()
            .filter(|s| s.num_frames > 0 && (s.start_frame + s.num_frames) as usize <= frames)
            .map(|s| {
                let rate = if s.rate.is_finite() && s.rate > 0.0 {
                    s.rate
                } else {
                    DEFAULT_MORPH_RATE
                };
                ViewAnimation {
                    name: s.name.clone(),
                    duration: (s.num_frames as f32 / rate).max(1.0 / 30.0),
                    frame_count: s.num_frames as i32,
                    tracks: Vec::new(),
                    morph: Some(MorphRun {
                        start_frame: s.start_frame as usize,
                        num_frames: s.num_frames as usize,
                        rate,
                    }),
                }
            });
        skin.animations.extend(sequences);
        if skin.animations.iter().any(|a| a.morph.is_some()) {
            skin.morph = Some(MorphFrames::from_ir(mesh));
        }
        Some(skin)
    }

    /// Build a skin directly from glTF joint transforms, inverse bind matrices,
    /// vertex skin weights, and animations (evaluated in glTF space).
    /// Place the skeleton with `base` (bind positions given to [`Skin::pose`]
    /// must already be transformed by it).
    pub fn with_base(mut self, base: Mat4) -> Self {
        self.base = base;
        self
    }

    /// Minimal identity skin for unskinned glTF meshes that only animate morph targets.
    pub(crate) fn for_gltf_morph(base: Mat4) -> Self {
        Skin {
            parents: vec![None],
            bind_local: vec![(Vec3::ZERO, Quat::IDENTITY, Vec3::ONE)],
            inverse_bind: vec![Mat4::IDENTITY],
            influences: Vec::new(),
            animations: Vec::new(),
            morph: None,
            gltf_space: true,
            base,
            game_scale: 1.0,
        }
    }

    pub fn from_gltf(
        parents: Vec<Option<usize>>,
        bind_local: Vec<(Vec3, Quat, Vec3)>,
        inverse_bind: Vec<Mat4>,
        influences: Vec<Vec<(usize, f32)>>,
        animations: Vec<ViewAnimation>,
    ) -> Option<Self> {
        if bind_local.is_empty()
            || parents.len() != bind_local.len()
            || inverse_bind.len() != bind_local.len()
            || influences.iter().all(|v| v.is_empty())
        {
            return None;
        }
        Some(Skin {
            parents,
            bind_local,
            inverse_bind,
            influences,
            animations,
            morph: None,
            gltf_space: true,
            base: Mat4::IDENTITY,
            game_scale: 1.0,
        })
    }

    fn globals(&self, locals: &[(Vec3, Quat, Vec3)]) -> Vec<Mat4> {
        let mut out = vec![Mat4::IDENTITY; locals.len()];
        let mut state = vec![0u8; locals.len()];
        fn eval(
            i: usize,
            parents: &[Option<usize>],
            locals: &[(Vec3, Quat, Vec3)],
            out: &mut [Mat4],
            state: &mut [u8],
        ) -> Mat4 {
            if state[i] == 2 {
                return out[i];
            }
            if state[i] == 1 {
                return Mat4::IDENTITY;
            }
            state[i] = 1;
            let (t, r, s) = locals[i];
            let local = Mat4::from_scale_rotation_translation(s, r, t);
            let parent = parents[i]
                .filter(|&p| p < locals.len())
                .map_or(Mat4::IDENTITY, |p| eval(p, parents, locals, out, state));
            out[i] = parent * local;
            state[i] = 2;
            out[i]
        }
        for i in 0..locals.len() {
            eval(i, &self.parents, locals, &mut out, &mut state);
        }
        out
    }

    /// A glTF joint's default transform can differ from its bind transform.
    fn has_gltf_rest_transform(&self) -> bool {
        self.gltf_space
            && self
                .globals(&self.bind_local)
                .iter()
                .zip(&self.inverse_bind)
                .any(|(g, ib)| !(*g * *ib).abs_diff_eq(Mat4::IDENTITY, 1e-3))
    }

    pub(crate) fn gltf_rest_pose(
        &self,
        positions: &[[f32; 3]],
        normals: &[[f32; 3]],
    ) -> Option<Pose> {
        self.has_gltf_rest_transform()
            .then(|| self.pose_layers(&[], positions, normals).0)
    }

    /// Pose `positions`/`normals` (bind pose) with `anim` at `time` seconds.
    pub fn pose(
        &self,
        anim: &ViewAnimation,
        time: f32,
        positions: &[[f32; 3]],
        normals: &[[f32; 3]],
    ) -> Pose {
        self.pose_layers(
            &[AnimLayer {
                anim,
                time,
                weight: 1.0,
                mask: None,
            }],
            positions,
            normals,
        )
        .0
    }

    /// Bones under (and including) the first bone whose name contains
    /// `root` (case-insensitive), as a mask for [`AnimLayer::mask`]. `names`
    /// are the mesh's bone names in skeleton order.
    pub fn bone_mask(&self, names: &[String], root: &str) -> Option<Vec<bool>> {
        let root = root.to_ascii_lowercase();
        let start = names
            .iter()
            .position(|n| n.to_ascii_lowercase().contains(&root))?;
        let mut mask = vec![false; self.parents.len()];
        for (i, m) in mask.iter_mut().enumerate() {
            let mut b = Some(i);
            let mut guard = 0;
            while let Some(j) = b {
                if j == start {
                    *m = true;
                    break;
                }
                b = self.parents.get(j).copied().flatten();
                guard += 1;
                if guard > 512 {
                    break;
                }
            }
        }
        Some(mask)
    }

    /// Pose with several animations mixed in order: each layer blends its
    /// bones (all, or those in its mask) over what the layers before it
    /// left, by `weight`. Also returns each bone's frame in mesh space
    /// (Unreal units), for attaching things to bones.
    pub fn pose_layers(
        &self,
        layers: &[AnimLayer],
        positions: &[[f32; 3]],
        normals: &[[f32; 3]],
    ) -> (Pose, Vec<Mat4>) {
        // Vertex animation replaces the bind frame; the topmost layer carrying
        // morph frames wins (frames do not mix), even under a bone-only layer.
        let morphed = self.morph.as_ref().and_then(|frames| {
            let layer = layers
                .iter()
                .rev()
                .find(|l| l.weight > 0.0 && l.anim.morph.is_some())?;
            Some(frames.pose(layer.anim.morph?, layer.time, positions, normals))
        });
        let (positions, normals) = match &morphed {
            Some((p, n)) => (p.as_slice(), n.as_slice()),
            None => (positions, normals),
        };
        let mut locals: Vec<(Vec3, Quat, Vec3)> = self.bind_local.clone();
        for layer in layers {
            let w = layer.weight.clamp(0.0, 1.0);
            if w <= 0.0 || layer.anim.tracks.is_empty() {
                continue;
            }
            for (i, (bind, cur)) in self.bind_local.iter().zip(locals.iter_mut()).enumerate() {
                if layer
                    .mask
                    .is_some_and(|m| !m.get(i).copied().unwrap_or(false))
                {
                    continue;
                }
                let (t, r, s) = match layer.anim.tracks.get(i).and_then(|t| t.as_ref()) {
                    Some(track) => {
                        let (t, r, s) = track.sample(layer.time);
                        // glTF joints and inverse binds are evaluated in glTF space.
                        let s = s.map(|v| {
                            if self.gltf_space {
                                Vec3::new(v.x, v.z, v.y)
                            } else {
                                v
                            }
                        });
                        (
                            t.unwrap_or(bind.0),
                            r.unwrap_or(bind.1),
                            s.unwrap_or(bind.2),
                        )
                    }
                    None => *bind,
                };
                if w >= 1.0 {
                    *cur = (t, r, s);
                } else {
                    cur.0 = cur.0.lerp(t, w);
                    cur.2 = cur.2.lerp(s, w);
                    let r = if cur.1.dot(r) < 0.0 { -r } else { r };
                    cur.1 = cur.1.slerp(r, w).normalize();
                }
            }
        }
        let globals: Vec<Mat4> = self
            .globals(&locals)
            .iter()
            .map(|g| self.base * *g)
            .collect();
        let base_inverse = self.base.inverse();
        let skinning: Vec<Mat4> = globals
            .iter()
            .zip(&self.inverse_bind)
            .map(|(g, ib)| *g * *ib * base_inverse)
            .collect();

        let mut out_p = Vec::with_capacity(positions.len());
        let mut out_n = Vec::with_capacity(positions.len());
        for (i, p) in positions.iter().enumerate() {
            let p_orig = Vec3::from(*p);
            let n_orig = Vec3::from(normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]));
            let infl = self.influences.get(i).map(Vec::as_slice).unwrap_or(&[]);
            let total: f32 = infl.iter().map(|(_, w)| w).sum();
            if infl.is_empty() || total <= 0.0 {
                out_p.push(p_orig.to_array());
                out_n.push(n_orig.to_array());
                continue;
            }
            let (p, n) = if self.gltf_space {
                (
                    Vec3::new(p_orig.x, p_orig.z, p_orig.y) * 0.01,
                    Vec3::new(n_orig.x, n_orig.z, n_orig.y),
                )
            } else {
                (p_orig, n_orig)
            };
            let mut sp = Vec3::ZERO;
            let mut sn = Vec3::ZERO;
            for &(bone, w) in infl {
                let Some(m) = skinning.get(bone) else {
                    continue;
                };
                sp += m.transform_point3(p) * (w / total);
                sn += m.transform_vector3(n) * (w / total);
            }
            if self.gltf_space {
                sp = Vec3::new(sp.x, sp.z, sp.y) * 100.0;
                sn = Vec3::new(sn.x, sn.z, sn.y);
            }
            out_p.push(sp.to_array());
            out_n.push(sn.normalize_or(Vec3::Z).to_array());
        }
        let bones = globals
            .iter()
            .map(|m| {
                let t = m.w_axis.truncate();
                if self.gltf_space {
                    Vec3::new(t.x, t.z, t.y) * 100.0
                } else {
                    t
                }
            })
            .collect();
        let frames = if self.gltf_space {
            // glTF metres, Y up -> Unreal units, Z up (a mirror both sides).
            let swap = Mat4::from_cols(glam::Vec4::X, glam::Vec4::Z, glam::Vec4::Y, glam::Vec4::W);
            globals
                .iter()
                .map(|g| {
                    let mut m = swap * *g * swap;
                    m.w_axis = (m.w_axis.truncate() * 100.0).extend(1.0);
                    m
                })
                .collect()
        } else {
            globals
        };
        (
            Pose {
                positions: out_p,
                normals: out_n,
                bones,
            },
            frames,
        )
    }
}

impl ViewAnimation {
    fn from_ir(seq: &IrAnimSequence, bone_count: usize) -> Self {
        let mut tracks = vec![None; bone_count];
        let mut duration = 0.0f32;
        for t in &seq.tracks {
            if t.bone >= bone_count || t.times.is_empty() {
                continue;
            }
            duration = duration.max(*t.times.last().unwrap());
            tracks[t.bone] = Some(Track {
                rot_times: if t.rotations.is_empty() {
                    Vec::new()
                } else {
                    t.times.clone()
                },
                rotations: t.rotations.iter().copied().map(ir_quat).collect(),
                trans_times: if t.translations.is_empty() {
                    Vec::new()
                } else {
                    t.times.clone()
                },
                translations: t.translations.iter().map(|p| Vec3::from(*p)).collect(),
                scale_times: t.times[..t.times.len().min(t.scales.len())].to_vec(),
                scales: t.scales.iter().copied().map(Vec3::from).collect(),
                scale_step: false,
                rot_step: false,
                trans_step: false,
            });
        }
        if seq.num_frames > 0 && seq.rate > 0.0 {
            duration = duration.max(seq.num_frames as f32 / seq.rate);
        }
        ViewAnimation {
            name: seq.name.clone(),
            duration: duration.max(1.0 / 30.0),
            frame_count: seq.num_frames,
            tracks,
            morph: None,
        }
    }

    /// Time of a glTF key on the channel with the most samples.
    pub fn key_time(&self, frame: usize) -> Option<f32> {
        let times = self
            .tracks
            .iter()
            .flatten()
            .flat_map(|t| [&t.rot_times, &t.trans_times, &t.scale_times])
            .max_by_key(|times| times.len())?;
        times.get(frame).or_else(|| times.last()).copied()
    }

    /// Build an animation directly from glTF joint tracks.
    pub fn from_raw_tracks(name: String, raw: Vec<Option<RawTrack>>) -> Self {
        let mut duration = 0.0f32;
        let tracks = raw
            .into_iter()
            .map(|opt| {
                opt.map(|rt| {
                    if let Some(&last) = rt.rot_times.last() {
                        duration = duration.max(last);
                    }
                    if let Some(&last) = rt.trans_times.last() {
                        duration = duration.max(last);
                    }
                    if let Some(&last) = rt.scale_times.last() {
                        duration = duration.max(last);
                    }
                    Track {
                        rot_times: rt.rot_times,
                        rotations: rt.rotations,
                        rot_step: rt.rot_step,
                        trans_times: rt.trans_times,
                        translations: rt.translations,
                        trans_step: rt.trans_step,
                        scale_times: rt.scale_times,
                        scales: rt.scales,
                        scale_step: rt.scale_step,
                    }
                })
            })
            .collect();
        ViewAnimation {
            name,
            duration: duration.max(1.0 / 30.0),
            frame_count: 0,
            tracks,
            morph: None,
        }
    }
}

fn sample_span(times: &[f32], time: f32) -> (usize, usize, f32) {
    match times.iter().position(|&k| k > time) {
        Some(0) => (0, 0, 0.0),
        Some(next) => {
            let prev = next - 1;
            let span = times[next] - times[prev];
            let f = if span > 0.0 {
                (time - times[prev]) / span
            } else {
                0.0
            };
            (prev, next, f.clamp(0.0, 1.0))
        }
        None => {
            let last = times.len() - 1;
            (last, last, 0.0)
        }
    }
}

impl Track {
    /// Sample at `time` (linear/slerp or step hold), clamped to the keys.
    fn sample(&self, time: f32) -> (Option<Vec3>, Option<Quat>, Option<Vec3>) {
        let pick = |len: usize, i: usize| i.min(len.saturating_sub(1));
        let sample_vec = |keys: &[Vec3], times: &[f32], step: bool| {
            (!keys.is_empty() && !times.is_empty()).then(|| {
                let (a, b, f) = sample_span(times, time);
                let start = keys[pick(keys.len(), a)];
                if step {
                    start
                } else {
                    start.lerp(keys[pick(keys.len(), b)], f)
                }
            })
        };
        let t = sample_vec(&self.translations, &self.trans_times, self.trans_step);
        let s = sample_vec(&self.scales, &self.scale_times, self.scale_step);
        let r = (!self.rotations.is_empty() && !self.rot_times.is_empty()).then(|| {
            let (a, b, f) = sample_span(&self.rot_times, time);
            let n = self.rotations.len();
            if self.rot_step {
                self.rotations[pick(n, a)]
            } else {
                self.rotations[pick(n, a)].slerp(self.rotations[pick(n, b)], f)
            }
        });
        (t, r, s)
    }
}

/// Playback state for the first model in a scene: which animation, where in
/// it, and how fast. Embedding tools can reuse it with their own scene.
#[derive(Debug, Clone)]
pub struct AnimPlayer {
    pub current: Option<usize>,
    pub time: f32,
    pub playing: bool,
    pub speed: f32,
    pub looping: bool,
    scene_revision: Option<u64>,
    applied: Option<(usize, f32)>,
}

impl Default for AnimPlayer {
    fn default() -> Self {
        AnimPlayer {
            current: None,
            time: 0.0,
            playing: false,
            speed: 1.0,
            looping: true,
            scene_revision: None,
            applied: None,
        }
    }
}

impl AnimPlayer {
    /// Start `index` from the beginning.
    pub fn play(&mut self, index: usize) {
        self.current = Some(index);
        self.time = 0.0;
        self.playing = true;
    }

    /// Back to the bind pose.
    pub fn stop(&mut self) {
        self.current = None;
        self.playing = false;
        self.time = 0.0;
    }

    /// Keep the current selection through a scene edit that did not change
    /// the posed asset (photo mode standing it in a map, say).
    pub fn adopt_scene(&mut self, scene: &crate::scene::Scene) {
        self.scene_revision = Some(scene.revision());
    }

    /// Advance by `dt` seconds and pose model 0. Returns true while playing.
    pub fn tick(&mut self, dt: f32, scene: &mut crate::scene::Scene) -> bool {
        let changed = self.scene_revision != Some(scene.revision());
        if changed {
            // New asset: drop the old selection.
            self.scene_revision = Some(scene.revision());
            self.stop();
            self.applied = None;
        }
        let Some(model) = scene.models().first() else {
            return false;
        };
        let mesh = model.mesh.clone();
        let Some(skin) = mesh.skin.as_ref() else {
            return false;
        };
        let Some(anim) = self.current.and_then(|i| skin.animations.get(i)) else {
            if self.applied.take().is_some() || (changed && skin.gltf_space && model.pose.is_none())
            {
                scene.set_pose(0, skin.gltf_rest_pose(&mesh.positions, &mesh.normals));
            }
            return false;
        };
        if self.playing {
            let safe_dt = if dt.is_finite() && dt > 0.0 { dt } else { 0.0 };
            let safe_speed = if self.speed.is_finite() && self.speed >= 0.0 {
                self.speed
            } else {
                0.0
            };
            if anim.duration <= 0.0 || !anim.duration.is_finite() {
                self.time = 0.0;
                self.playing = false;
            } else {
                self.time += safe_dt * safe_speed;
                if self.time > anim.duration {
                    if self.looping {
                        self.time %= anim.duration;
                    } else {
                        self.time = anim.duration;
                        self.playing = false;
                    }
                }
                if !self.time.is_finite() || self.time < 0.0 {
                    self.time = 0.0;
                }
            }
        }
        let key = (self.current.unwrap_or(0), self.time);
        if self.applied != Some(key) {
            self.applied = Some(key);
            scene.set_pose(
                0,
                Some(skin.pose(anim, self.time, &mesh.positions, &mesh.normals)),
            );
        }
        self.playing
    }

    /// Transport bar: animation picker, play/pause/stop, scrubber, speed.
    pub fn ui(&mut self, ui: &mut egui::Ui, skin: Option<&Skin>) {
        let Some(skin) = skin.filter(|s| !s.animations.is_empty()) else {
            ui.label(
                egui::RichText::new("No animations")
                    .size(11.0)
                    .color(crate::theme::text_dim()),
            );
            return;
        };
        ui.horizontal(|ui| {
            let label = self
                .current
                .and_then(|i| skin.animations.get(i))
                .map_or("Default stance", |a| a.name.as_str());
            let mut pick = None;
            let combo = egui::ComboBox::from_id_salt("anim_pick")
                .selected_text(format!("🏃 {label}"))
                .width(170.0)
                .height(360.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(self.current.is_none(), "Default stance")
                        .on_hover_text("Reset to the character's resting bind pose")
                        .clicked()
                    {
                        self.stop();
                    }
                    for (i, a) in skin.animations.iter().enumerate() {
                        if ui
                            .selectable_label(self.current == Some(i), &a.name)
                            .clicked()
                        {
                            pick = Some(i);
                        }
                    }
                });
            crate::viewport::name_combo(&combo.response, "Animation");
            if let Some(i) = pick {
                self.play(i);
            }
            let has_anim = self.current.is_some();
            let icon = if self.playing { "⏸" } else { "▶" };
            if ui
                .add_enabled(
                    has_anim || !skin.animations.is_empty(),
                    egui::Button::new(icon),
                )
                .on_hover_text("Play / pause")
                .clicked()
            {
                if self.current.is_none() {
                    self.play(0);
                } else {
                    self.playing = !self.playing;
                }
            }
            if ui
                .add_enabled(has_anim, egui::Button::new("⏹"))
                .on_hover_text("Stop (default stance)")
                .clicked()
            {
                self.stop();
            }
            ui.toggle_value(&mut self.looping, "🔁")
                .on_hover_text("Loop");
            let combo = egui::ComboBox::from_id_salt("anim_speed")
                .selected_text(format!("{}×", self.speed))
                .width(56.0)
                .show_ui(ui, |ui| {
                    for s in [0.1, 0.25, 0.5, 1.0, 2.0] {
                        ui.selectable_value(&mut self.speed, s, format!("{s}×"));
                    }
                });
            crate::viewport::name_combo(&combo.response, "Playback speed");
            if let Some(anim) = self.current.and_then(|i| skin.animations.get(i)) {
                let fps = if anim.frame_count > 0 {
                    anim.frame_count as f32 / anim.duration
                } else {
                    30.0
                };
                let frame = (self.time * fps).floor() as i32;
                ui.label(
                    egui::RichText::new(format!(
                        "{:>5.2}s / {:.2}s · frame {frame}",
                        self.time, anim.duration
                    ))
                    .monospace()
                    .size(11.0)
                    .color(crate::theme::text_dim()),
                );
                ui.spacing_mut().slider_width = ui.available_width().max(60.0) - 8.0;
                let r = ui
                    .add(egui::Slider::new(&mut self.time, 0.0..=anim.duration).show_value(false));
                if r.dragged() {
                    self.playing = false;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unrealizer_core::ir::{IrBone, IrBoneTrack, IrInfluence, IrVertex};

    /// Two bones stacked on Z; one vertex bound to the child.
    fn rig() -> (IrSkeletalMesh, IrSkeleton) {
        let mut sk = IrSkeleton::new();
        sk.add_bone(IrBone::new("Root", -1));
        let mut child = IrBone::new("Child", 0);
        child.bind_translation = [0.0, 0.0, 10.0];
        sk.add_bone(child);
        let mut mesh = IrSkeletalMesh::new("m");
        let mut v = IrVertex::new([5.0, 0.0, 10.0], [0.0, 0.0]);
        v.influences.push(IrInfluence {
            bone: 1,
            weight: 1.0,
        });
        mesh.add_vertex(v);
        mesh.skeleton = sk.clone();
        (mesh, sk)
    }

    #[test]
    fn vertex_animation_sequences_play_as_animations() {
        use unrealizer_core::ir::{IrMorphSequence, IrMorphTarget};
        // One triangle in the XY plane on a root bone; frame 1 lifts it by 4,
        // frame 2 stands it up in the XZ plane.
        let mut sk = IrSkeleton::new();
        sk.add_bone(IrBone::new("root", -1));
        let mut mesh = IrSkeletalMesh::new("m");
        let bind = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        for p in bind {
            let mut v = IrVertex::new(p, [0.0, 0.0]);
            v.normal = [0.0, 0.0, -1.0];
            v.influences.push(IrInfluence {
                bone: 0,
                weight: 1.0,
            });
            mesh.add_vertex(v);
        }
        mesh.indices = vec![0, 1, 2];
        mesh.skeleton = sk.clone();
        let mut up = IrMorphTarget::new("frame_1");
        up.position_deltas = vec![[0.0, 0.0, 4.0]; 3];
        let mut stand = IrMorphTarget::new("frame_2");
        stand.position_deltas = vec![[0.0; 3], [0.0; 3], [0.0, -1.0, 1.0]];
        mesh.morph_targets = vec![up, stand];
        let seq = |name: &str, start_frame, num_frames, rate| IrMorphSequence {
            name: name.into(),
            start_frame,
            num_frames,
            rate,
        };
        mesh.morph_sequences = vec![
            seq("All", 0, 3, 10.0),
            seq("Stand", 2, 1, 0.0),
            seq("Past", 2, 5, 10.0),
        ];

        let skin = Skin::from_ir(&mesh, &sk, &[]).unwrap();
        // The run past the last frame is dropped.
        let names: Vec<&str> = skin.animations.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["All", "Stand"]);
        assert!((skin.animations[0].duration - 0.3).abs() < 1e-6);
        assert_eq!(skin.animations[0].frame_count, 3);

        let normals = [[0.0, 0.0, -1.0]; 3];
        let z = |pose: &Pose| pose.positions.iter().map(|p| p[2]).collect::<Vec<_>>();
        // Halfway between frame 0 and frame 1.
        let half = skin.pose(&skin.animations[0], 0.05, &bind, &normals);
        assert!(z(&half).iter().all(|z| (z - 2.0).abs() < 1e-4));
        // The winding follows the bind normals, so a lifted frame keeps them.
        assert!(half.normals.iter().all(|n| n[2] < -0.99));
        // Past the end holds the last frame; its normal is rebuilt.
        let end = skin.pose(&skin.animations[0], 9.0, &bind, &normals);
        assert!((Vec3::from(end.positions[2]) - Vec3::new(0.0, 0.0, 1.0)).length() < 1e-4);
        assert!(end.normals.iter().all(|n| n[1] > 0.99));
        // A one-frame sequence shows its frame at any time.
        let still = skin.pose(&skin.animations[1], 0.0, &bind, &normals);
        assert_eq!(still.positions, end.positions);
    }

    #[test]
    fn bind_pose_frame_leaves_vertices_in_place() {
        let (mesh, sk) = rig();
        let mut seq = IrAnimSequence::new("Idle");
        let mut t = IrBoneTrack::new(1);
        t.times = vec![0.0, 1.0];
        t.rotations = vec![[0.0, 0.0, 0.0, 1.0]; 2];
        t.translations = vec![[0.0, 0.0, 10.0]; 2];
        seq.tracks.push(t);
        let skin = Skin::from_ir(&mesh, &sk, &[seq]).unwrap();
        let pose = skin.pose(
            &skin.animations[0],
            0.5,
            &[[5.0, 0.0, 10.0]],
            &[[0.0, 0.0, 1.0]],
        );
        assert!((Vec3::from(pose.positions[0]) - Vec3::new(5.0, 0.0, 10.0)).length() < 1e-4);
    }

    #[test]
    fn squash_and_stretch_blends_with_bind_scale() {
        let (mesh, mut sk) = rig();
        sk.bones[1].bind_scale = [1.0, 2.0, 0.5];
        let mut seq = IrAnimSequence::new("Squash");
        let mut track = IrBoneTrack::new(1);
        track.times = vec![0.0, 1.0];
        track.scales = vec![[1.0, 2.0, 0.5], [1.0, 1.0, 1.0]];
        seq.tracks.push(track);
        let mut idle = seq.clone();
        idle.tracks[0].scales.clear();
        let skin = Skin::from_ir(&mesh, &sk, &[seq, idle]).unwrap();
        let bind = [[0.0, 4.0, 12.0]];
        let halfway = skin.pose(&skin.animations[0], 0.5, &bind, &[]);
        assert_eq!(halfway.positions[0], [0.0, 3.0, 13.0]);
        let layer = |index: usize, weight| AnimLayer {
            anim: &skin.animations[index],
            time: 1.0,
            weight,
            mask: None,
        };
        let (pose, _) = skin.pose_layers(&[layer(0, 1.0), layer(1, 0.5)], &bind, &[]);
        assert_eq!(pose.positions, halfway.positions);
    }

    #[test]
    fn gltf_scale_only_track_respects_axes_and_step_keys() {
        let anim = ViewAnimation::from_raw_tracks(
            "Squash".into(),
            vec![Some(RawTrack {
                scale_times: vec![0.0, 2.0],
                scales: vec![Vec3::ONE, Vec3::new(1.0, 2.0, 0.5)],
                scale_step: true,
                ..RawTrack::default()
            })],
        );
        assert_eq!(anim.duration, 2.0);
        let skin = Skin::from_gltf(
            vec![None],
            vec![(Vec3::ZERO, Quat::IDENTITY, Vec3::ONE)],
            vec![Mat4::IDENTITY],
            vec![vec![(0, 1.0)]],
            vec![anim],
        )
        .unwrap();
        let bind = [[100.0; 3]];
        let pose = |time| skin.pose(&skin.animations[0], time, &bind, &[]);
        assert_eq!(pose(1.0).positions[0], bind[0]);
        assert_eq!(pose(2.0).positions[0], [100.0, 200.0, 50.0]);
    }

    #[test]
    fn rotating_the_child_swings_its_vertex() {
        let (mesh, sk) = rig();
        let mut seq = IrAnimSequence::new("Turn");
        let mut t = IrBoneTrack::new(1);
        t.times = vec![0.0, 1.0];
        let q = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
        t.rotations = vec![[0.0, 0.0, 0.0, 1.0], [q.x, q.y, q.z, q.w]];
        t.translations = vec![[0.0, 0.0, 10.0]; 2];
        seq.tracks.push(t);
        let skin = Skin::from_ir(&mesh, &sk, &[seq]).unwrap();
        let pose = skin.pose(
            &skin.animations[0],
            1.0,
            &[[5.0, 0.0, 10.0]],
            &[[0.0, 0.0, 1.0]],
        );
        let p = Vec3::from(pose.positions[0]);
        assert!((p - Vec3::new(0.0, 5.0, 10.0)).length() < 1e-3, "{p:?}");
        // Halfway is a slerp, still on the circle.
        let half = skin.pose(
            &skin.animations[0],
            0.5,
            &[[5.0, 0.0, 10.0]],
            &[[0.0, 0.0, 1.0]],
        );
        assert!(
            ((Vec3::from(half.positions[0]) - Vec3::new(0.0, 0.0, 10.0)).length() - 5.0).abs()
                < 1e-3
        );
    }

    #[test]
    fn player_poses_model_and_resets_on_new_asset() {
        let (mesh, sk) = rig();
        let mut seq = IrAnimSequence::new("Idle");
        let mut t = IrBoneTrack::new(1);
        t.times = vec![0.0, 1.0];
        t.rotations = vec![[0.0, 0.0, 0.0, 1.0]; 2];
        t.translations = vec![[0.0, 0.0, 10.0], [0.0, 0.0, 20.0]];
        seq.tracks.push(t);
        let mut view =
            crate::scene::ViewMesh::from_ir(&mesh, crate::scene::AssetKind::Character, "t", &[]);
        view.skin = Skin::from_ir(&mesh, &sk, &[seq]).map(std::sync::Arc::new);
        let mut scene = crate::scene::Scene::default();
        scene.set_single(view.clone());

        let mut player = AnimPlayer::default();
        player.tick(0.0, &mut scene);
        player.play(0);
        assert!(player.tick(0.5, &mut scene));
        let z = scene.models()[0].pose.as_ref().unwrap().positions[0][2];
        assert!((z - 15.0).abs() < 1e-3, "{z}");
        // Looping wraps time.
        player.tick(0.75, &mut scene);
        assert!((player.time - 0.25).abs() < 1e-4);

        scene.set_single(view);
        assert!(!player.tick(0.1, &mut scene));
        assert!(player.current.is_none());
    }

    #[test]
    fn unskinned_meshes_have_no_skin() {
        let (mut mesh, sk) = rig();
        mesh.vertices[0].influences.clear();
        assert!(Skin::from_ir(&mesh, &sk, &[]).is_none());
    }

    #[test]
    fn gltf_exported_vertex_frames_play() {
        use unrealizer_core::ir::{
            ExportScaleMode, IrCharacter, IrMeshSection, IrMorphSequence, IrMorphTarget,
        };
        let mut ch = IrCharacter::new("test");
        (ch.mesh, ch.skeleton) = rig();
        ch.mesh.indices = vec![0, 0, 0];
        ch.mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        });
        let mut up = IrMorphTarget::new("up");
        up.position_deltas = vec![[0.0, 0.0, 4.0]];
        ch.mesh.morph_targets.push(up);
        ch.mesh.morph_sequences.push(IrMorphSequence {
            name: "Jump".into(),
            start_frame: 0,
            num_frames: 2,
            rate: 10.0,
        });
        let glb = unrealizer_core::export::gltf::export_character_glb_with_scale(
            &ch,
            ExportScaleMode::RawUu,
        )
        .unwrap();
        let (doc, buffers, _) = gltf::import_slice(&glb).unwrap();
        let mut view = crate::scene::ViewMesh::from_ir(
            &rig().0,
            crate::scene::AssetKind::Character,
            "test",
            &[],
        );
        view.skin = Skin::from_gltf(
            vec![None],
            vec![(Vec3::ZERO, Quat::IDENTITY, Vec3::ONE)],
            vec![Mat4::IDENTITY],
            vec![vec![(0, 1.0)]],
            vec![],
        )
        .map(std::sync::Arc::new);
        load_gltf_morphs(
            &mut view,
            &doc,
            &buffers,
            GltfMorphTarget {
                node_index: 0,
                mesh_index: 0,
                prim_index: 0,
            },
            &[],
        )
        .unwrap();
        assert_eq!(view.animation_names, ["Jump"]);
        let skin = view.skin.unwrap();
        let half = skin.pose(&skin.animations[0], 0.05, &view.positions, &view.normals);
        assert!((half.positions[0][2] - 12.0).abs() < 1e-4);
    }

    #[test]
    fn load_gltf_morphs_merges_by_animation_index_not_name_and_labels_unnamed() {
        use unrealizer_core::ir::{
            ExportScaleMode, IrCharacter, IrMeshSection, IrMorphSequence, IrMorphTarget,
        };
        let mut ch = IrCharacter::new("test");
        ch.mesh.vertices = vec![rig().0.vertices[0].clone()];
        ch.mesh.indices = vec![0, 0, 0];
        ch.mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        });
        let mut up = IrMorphTarget::new("up");
        up.position_deltas = vec![[0.0, 0.0, 4.0]];
        ch.mesh.morph_targets.push(up);
        ch.mesh.morph_sequences.push(IrMorphSequence {
            name: "Jump".into(),
            start_frame: 0,
            num_frames: 2,
            rate: 10.0,
        });
        let glb = unrealizer_core::export::gltf::export_character_glb_with_scale(
            &ch,
            ExportScaleMode::RawUu,
        )
        .unwrap();
        // Rebuild GLB with an extra animation entry sharing the same name "Jump"
        // (and an unnamed morph-only clip) while keeping the binary buffer intact.
        let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
        let mut json: serde_json::Value = serde_json::from_slice(&glb[20..20 + json_len]).unwrap();
        let bin_start = 20 + json_len + 8;
        let bin = &glb[bin_start..];
        let base_anim = json["animations"][0].clone();
        let mut unnamed = base_anim.clone();
        unnamed.as_object_mut().unwrap().remove("name");
        json["animations"] = serde_json::Value::Array(vec![
            serde_json::json!({"name": "Jump", "channels": [], "samplers": []}),
            base_anim,
            unnamed,
        ]);
        let mut json_bytes = serde_json::to_vec(&json).unwrap();
        while !json_bytes.len().is_multiple_of(4) {
            json_bytes.push(b' ');
        }
        let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut rebuilt = Vec::with_capacity(total);
        rebuilt.extend_from_slice(b"glTF");
        rebuilt.extend_from_slice(&2u32.to_le_bytes());
        rebuilt.extend_from_slice(&(total as u32).to_le_bytes());
        rebuilt.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        rebuilt.extend_from_slice(b"JSON");
        rebuilt.extend_from_slice(&json_bytes);
        rebuilt.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        rebuilt.extend_from_slice(b"BIN\0");
        rebuilt.extend_from_slice(bin);

        let (doc, buffers, _) = gltf::import_slice(&rebuilt).unwrap();
        let make_view = |skel_name: &str| {
            let mut view = crate::scene::ViewMesh::from_ir(
                &rig().0,
                crate::scene::AssetKind::Character,
                "test",
                &[],
            );
            view.animation_names = vec![skel_name.into()];
            view.skin = Skin::from_gltf(
                vec![None],
                vec![(Vec3::ZERO, Quat::IDENTITY, Vec3::ONE)],
                vec![Mat4::IDENTITY],
                vec![vec![(0, 1.0)]],
                vec![ViewAnimation {
                    name: skel_name.into(),
                    duration: 1.0,
                    frame_count: 2,
                    tracks: vec![],
                    morph: None,
                }],
            )
            .map(std::sync::Arc::new);
            view
        };

        // Skeletal clip came from glTF animation index 0; morph clips are at 1 ("Jump") and 2 (unnamed).
        let mut distinct = make_view("Jump");
        load_gltf_morphs(
            &mut distinct,
            &doc,
            &buffers,
            GltfMorphTarget {
                node_index: 0,
                mesh_index: 0,
                prim_index: 0,
            },
            &[0],
        )
        .unwrap();
        assert_eq!(distinct.animation_names, ["Jump", "Jump", "Anim 2"]);
        let skin = distinct.skin.unwrap();
        assert!(skin.animations[0].morph.is_none());
        assert!(skin.animations[1].morph.is_some());
        assert!(skin.animations[2].morph.is_some());

        // When the skeletal clip shares glTF animation index 1 with the morph clip, they merge.
        let mut merged = make_view("Jump");
        load_gltf_morphs(
            &mut merged,
            &doc,
            &buffers,
            GltfMorphTarget {
                node_index: 0,
                mesh_index: 0,
                prim_index: 0,
            },
            &[1],
        )
        .unwrap();
        assert_eq!(merged.animation_names, ["Jump", "Anim 2"]);
        let skin = merged.skin.unwrap();
        assert!(skin.animations[0].morph.is_some());
        assert!(skin.animations[1].morph.is_some());
    }

    #[test]
    fn pose_layers_keeps_morph_and_skeletal_in_both_orders() {
        let (mesh, sk) = rig();
        let mut seq = IrAnimSequence::new("Lift");
        let mut t = IrBoneTrack::new(1);
        t.times = vec![0.0, 1.0];
        t.rotations = vec![[0.0, 0.0, 0.0, 1.0]; 2];
        t.translations = vec![[0.0, 0.0, 30.0]; 2];
        seq.tracks.push(t);
        let mut skin = Skin::from_ir(&mesh, &sk, &[seq]).unwrap();
        skin.morph = Some(MorphFrames {
            deltas: vec![vec![[0.0, 0.0, 4.0]]],
            indices: vec![0, 0, 0],
            weld: vec![0],
            flipped: false,
        });
        let bone_only = skin.animations[0].clone();
        let morph_only = ViewAnimation {
            name: "Blink".into(),
            duration: 1.0,
            frame_count: 1,
            tracks: vec![],
            morph: Some(MorphRun {
                start_frame: 1,
                num_frames: 1,
                rate: 1.0,
            }),
        };
        let pos = [[5.0, 0.0, 10.0]];
        let norm = [[0.0, 0.0, 1.0]];
        // Base is 10; bone lift moves root from 10 to 30 (+20); morph adds +4 => 34.
        for layers in [
            [
                AnimLayer {
                    anim: &morph_only,
                    time: 0.0,
                    weight: 1.0,
                    mask: None,
                },
                AnimLayer {
                    anim: &bone_only,
                    time: 0.0,
                    weight: 1.0,
                    mask: None,
                },
            ],
            [
                AnimLayer {
                    anim: &bone_only,
                    time: 0.0,
                    weight: 1.0,
                    mask: None,
                },
                AnimLayer {
                    anim: &morph_only,
                    time: 0.0,
                    weight: 1.0,
                    mask: None,
                },
            ],
        ] {
            let posed = skin.pose_layers(&layers, &pos, &norm).0;
            assert!((posed.positions[0][2] - 34.0).abs() < 1e-4, "{posed:?}");
        }
    }

    #[test]
    fn gltf_rest_pose_preserves_skin_input() {
        let (mesh, _) = rig();
        let mut view =
            crate::scene::ViewMesh::from_ir(&mesh, crate::scene::AssetKind::Character, "t", &[]);
        view.skin = Skin::from_gltf(
            vec![None],
            vec![(Vec3::X, Quat::IDENTITY, Vec3::ONE)],
            vec![Mat4::IDENTITY],
            vec![vec![(0, 1.0)]],
            vec![],
        )
        .map(std::sync::Arc::new);
        let mut scene = crate::scene::Scene::default();
        scene.set_single(view);
        AnimPlayer::default().tick(0.0, &mut scene);
        let model = &scene.models()[0];
        assert_eq!(model.mesh.positions[0][0], 5.0);
        let pose = model.pose.as_ref().unwrap();
        assert!((pose.positions[0][0] - 105.0).abs() < 1e-4);
        assert_eq!(pose.bones[0].x, 100.0);
        let mut viewport = crate::viewport::Viewport::default();
        viewport.frame_scene(&scene);
        assert!((viewport.camera.target.x - 105.0).abs() < 1e-4);
        scene.set_pose(0, None);
        crate::photo::apply_pose(&mut scene, &Default::default()).unwrap();
        let camera = crate::photo::shot_camera(&scene, &Default::default(), 1.0);
        assert!((camera.target.x - 105.0).abs() < 1e-4);
    }

    #[test]
    fn key_time_uses_longest_channel_and_clamps() {
        let anim = ViewAnimation::from_raw_tracks(
            "Walk".into(),
            vec![Some(RawTrack {
                trans_times: vec![0.0, 0.2, 1.0],
                scale_times: vec![0.0, 1.0],
                ..Default::default()
            })],
        );
        assert_eq!(anim.key_time(1), Some(0.2));
        assert_eq!(anim.key_time(9), Some(1.0));
    }

    #[test]
    fn gltf_skin_poses_without_nan() {
        let parents = vec![None, Some(0)];
        let bind_local = vec![
            (Vec3::ZERO, Quat::IDENTITY, Vec3::ONE),
            (Vec3::new(0.0, 0.1, 0.0), Quat::IDENTITY, Vec3::ONE),
        ];
        let ibms = vec![
            Mat4::IDENTITY,
            Mat4::from_translation(Vec3::new(0.0, -0.1, 0.0)),
        ];
        let anim = ViewAnimation::from_raw_tracks(
            "Turn".into(),
            vec![
                None,
                Some(RawTrack {
                    rot_times: vec![0.0, 1.0],
                    rotations: vec![
                        Quat::IDENTITY,
                        Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
                    ],
                    rot_step: false,
                    trans_times: vec![0.0, 2.0],
                    translations: vec![Vec3::new(0.0, 0.1, 0.0), Vec3::new(0.0, 0.2, 0.0)],
                    trans_step: false,
                    ..RawTrack::default()
                }),
            ],
        );
        let skin = Skin::from_gltf(parents, bind_local, ibms, vec![vec![(1, 1.0)]], vec![anim])
            .expect("gltf skin");
        let pose_half = skin.pose(
            &skin.animations[0],
            0.5,
            &[[5.0, 0.0, 10.0]],
            &[[1.0, 0.0, 0.0]],
        );
        assert!(pose_half.positions[0].iter().all(|v| v.is_finite()));
        let pose = skin.pose(
            &skin.animations[0],
            1.0,
            &[[5.0, 0.0, 10.0]],
            &[[1.0, 0.0, 0.0]],
        );
        assert!(pose.positions[0].iter().all(|v| v.is_finite()));
        // 90° around Y maps [0.05, 0, 0] -> [0, 0, -0.05] in glTF -> [0, -0.05*100, ...] + Z up shift.
        assert!(
            (pose.positions[0][1] - (-5.0)).abs() < 1e-2,
            "{:?}",
            pose.positions[0]
        );
        assert!(
            (pose.positions[0][2] - 15.0).abs() < 1e-2,
            "{:?}",
            pose.positions[0]
        );

        // Cyclic parent links must terminate without hanging and produce finite poses.
        let cyclic = Skin::from_gltf(
            vec![Some(1), Some(0)],
            vec![
                (Vec3::ZERO, Quat::IDENTITY, Vec3::ONE),
                (Vec3::ZERO, Quat::IDENTITY, Vec3::ONE),
            ],
            vec![Mat4::IDENTITY; 2],
            vec![vec![(0, 1.0)]],
            vec![ViewAnimation::from_raw_tracks(
                "Step".into(),
                vec![
                    Some(RawTrack {
                        rot_times: vec![0.0, 1.0],
                        rotations: vec![Quat::IDENTITY, Quat::from_rotation_z(1.0)],
                        rot_step: true,
                        trans_times: Vec::new(),
                        translations: Vec::new(),
                        trans_step: true,
                        ..RawTrack::default()
                    }),
                    None,
                ],
            )],
        )
        .expect("cyclic skin");
        let step_pose = cyclic.pose(
            &cyclic.animations[0],
            0.5,
            &[[1.0, 0.0, 0.0]],
            &[[0.0, 0.0, 1.0]],
        );
        assert!((step_pose.positions[0][0] - 1.0).abs() < 1e-3);
    }

    #[test]
    fn player_adopt_scene_keeps_playback_across_material_edit_and_guards_bad_speed() {
        use crate::scene::{AssetKind, Scene, ViewMaterial, ViewMesh, ViewSection};

        let mut scene = Scene::default();
        let mesh = ViewMesh {
            name: "Rig".into(),
            kind: AssetKind::Character,
            game: None,
            source: String::new(),
            meters_per_unit: 0.01,
            positions: vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            uvs: vec![[0.0, 0.0]; 3],
            indices: vec![0, 1, 2],
            sections: vec![ViewSection {
                first_index: 0,
                index_count: 3,
                material: 0,
            }],
            materials: vec![ViewMaterial::untextured("Mat", 0)],
            bones: vec![crate::scene::ViewBone {
                name: "Root".into(),
                parent: None,
                position: Vec3::ZERO,
            }],
            animation_names: vec!["Idle".into()],
            morph_target_count: 0,
            skin: Some(std::sync::Arc::new(
                Skin::from_gltf(
                    vec![None],
                    vec![(Vec3::ZERO, Quat::IDENTITY, Vec3::ONE)],
                    vec![Mat4::IDENTITY],
                    vec![vec![(0, 1.0)]; 3],
                    vec![ViewAnimation::from_raw_tracks(
                        "Idle".into(),
                        vec![Some(RawTrack {
                            rot_times: vec![0.0, 1.0],
                            rotations: vec![Quat::IDENTITY, Quat::from_rotation_z(0.5)],
                            rot_step: false,
                            trans_times: Vec::new(),
                            translations: Vec::new(),
                            trans_step: false,
                            ..RawTrack::default()
                        })],
                    )],
                )
                .unwrap(),
            )),
            spawns: Vec::new(),
        };
        scene.set_single(mesh);
        let mut player = AnimPlayer::default();
        player.adopt_scene(&scene);
        player.play(0);
        assert!(player.tick(0.25, &mut scene));

        // Simulate a material edit bumping scene revision + adopt_scene keeping animation alive.
        assert!(scene.update_material(0, 0, |m| m.unlit = true));
        player.adopt_scene(&scene);
        assert!(player.tick(0.1, &mut scene));
        assert_eq!(player.current, Some(0));

        // NaN or negative speed must never produce NaN playback time.
        player.speed = f32::NAN;
        player.tick(0.1, &mut scene);
        assert!(player.time.is_finite());
        player.speed = -2.0;
        player.tick(0.1, &mut scene);
        assert!(player.time.is_finite() && player.time >= 0.0);
    }
}
