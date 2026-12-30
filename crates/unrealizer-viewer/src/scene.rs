// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Renderer-agnostic scene data the viewport draws.
//!
//! Everything here is plain data in canonical Unreal space (Z-up, centimetres,
//! left-handed), so any producer — a package reader, a glTF folder, or the
//! character part mixer — can hand the viewer a [`Scene`] without touching GPU
//! code. The viewport uploads whatever is in the scene and redraws when
//! [`Scene::revision`] changes.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use glam::{Mat4, Vec3};

use crate::anim::{Pose, Skin};
use unrealizer_core::ir::material::{legacy_blend_mode, BlendMode, IrMaterial, PF_UNLIT};
use unrealizer_core::ir::{
    gltf_scale_to_m, ExportScaleMode, IrReflection, IrSkeletalMesh, IrTexture,
};

/// An RGBA8 image, row-major, top-to-bottom.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewImage {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl ViewImage {
    /// Base mip of an IR texture, if it has one.
    pub fn from_ir(texture: &IrTexture) -> Option<Self> {
        let mip = texture.mips.first()?;
        Some(ViewImage {
            name: texture.name.clone(),
            width: mip.width,
            height: mip.height,
            pixels: mip.pixels.clone(),
        })
    }
}

/// One material slot as the viewer shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewMaterial {
    pub name: String,
    pub base_color: [f32; 4],
    pub texture: Option<Arc<ViewImage>>,
    /// Tangent-space normal map in glTF's convention (OpenGL, +Y up).
    pub normal_map: Option<Arc<ViewImage>>,
    /// Cut out texels below `alpha_cutoff` (masked materials).
    pub masked: bool,
    pub blend_mode: BlendMode,
    pub alpha_cutoff: f32,
    pub unlit: bool,
    /// Hide faces whose normal points away from the camera (map builder
    /// rooms: see inside a carved room from outside it).
    pub one_sided: bool,
    /// Physically based surface terms (Photo Mode shading, glow everywhere).
    pub surface: Surface,
}

/// Roughness, metalness and glow, as glTF's metallic-roughness model has
/// them. Legacy Unreal materials have none, so they keep the defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct Surface {
    pub roughness: f32,
    pub metallic: f32,
    /// glTF packing: roughness in G, metalness in B (linear).
    pub metal_rough_map: Option<Arc<ViewImage>>,
    /// Linear glow colour; multiplies `emissive_map` when there is one.
    pub emissive: [f32; 3],
    pub emissive_map: Option<Arc<ViewImage>>,
    /// UE2 env-map specular: a latitude-longitude environment (sRGB) looked
    /// up by the reflected view ray and added on top, scaled by
    /// `reflection_mask` (R, mesh UVs).
    pub reflection: Option<Arc<ViewImage>>,
    pub reflection_mask: Option<Arc<ViewImage>>,
    /// The imported glTF material was single-sided. Kept for export only:
    /// hiding back faces on screen would blank maps seen from outside.
    pub single_sided: bool,
}

impl Default for Surface {
    fn default() -> Self {
        Surface {
            roughness: 0.7,
            metallic: 0.0,
            metal_rough_map: None,
            emissive: [0.0; 3],
            emissive_map: None,
            reflection: None,
            reflection_mask: None,
            single_sided: false,
        }
    }
}

impl ViewMaterial {
    pub fn untextured(name: impl Into<String>, slot: usize) -> Self {
        ViewMaterial {
            name: name.into(),
            base_color: slot_color(slot),
            texture: None,
            normal_map: None,
            masked: false,
            blend_mode: BlendMode::Opaque,
            alpha_cutoff: 0.5,
            unlit: false,
            one_sided: false,
            surface: Surface::default(),
        }
    }
}

/// A contiguous run of triangle indices drawn with one material.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewSection {
    pub material: usize,
    pub first_index: u32,
    pub index_count: u32,
}

/// A bone in bind pose, already resolved to model space.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewBone {
    pub name: String,
    pub parent: Option<usize>,
    pub position: Vec3,
}

/// What kind of asset a mesh came from (shown in the Details panel).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetKind {
    Character,
    StaticMesh,
    VertexMesh,
    Map,
    Gltf,
}

impl AssetKind {
    pub fn label(self) -> &'static str {
        match self {
            AssetKind::Character => "Skeletal Mesh",
            AssetKind::StaticMesh => "Static Mesh",
            AssetKind::VertexMesh => "Vertex Mesh",
            AssetKind::Map => "Map",
            AssetKind::Gltf => "glTF Scene",
        }
    }
}

/// A triangle mesh ready for display.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewMesh {
    pub name: String,
    pub kind: AssetKind,
    /// Detected Unreal Engine title, when loaded from an Unreal package.
    pub game: Option<unrealizer_core::games::catalog::Title>,
    /// Where it came from, e.g. `UE2 · HumanFemaleA.ukx`.
    pub source: String,
    /// Real size of one unit, for saving.
    pub meters_per_unit: f32,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    pub sections: Vec<ViewSection>,
    pub materials: Vec<ViewMaterial>,
    pub bones: Vec<ViewBone>,
    pub animation_names: Vec<String>,
    pub morph_target_count: usize,
    /// Skinning data and playable animations (skeletal meshes only).
    pub skin: Option<Arc<Skin>>,
    /// Player starts (maps only): where photo mode stands a character.
    pub spawns: Vec<Spawn>,
}

/// A spawn point in a map, Unreal space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spawn {
    pub position: Vec3,
    /// Facing, radians around Z.
    pub yaw: f32,
}

impl ViewMesh {
    /// Convert an IR mesh. `textures` holds optional per-slot skins.
    pub fn from_ir(
        mesh: &IrSkeletalMesh,
        kind: AssetKind,
        source: impl Into<String>,
        textures: &[Option<IrTexture>],
    ) -> Self {
        let positions = mesh.vertices.iter().map(|v| v.position).collect();
        let normals = mesh.vertices.iter().map(|v| v.normal).collect();
        let uvs = mesh.vertices.iter().map(|v| v.uv).collect();

        let slot_count = mesh
            .materials
            .len()
            .max(textures.len())
            .max(
                mesh.sections
                    .iter()
                    .map(|s| s.material_index.max(0) as usize + 1)
                    .max()
                    .unwrap_or(0),
            )
            .max(1);
        let materials = (0..slot_count)
            .map(|slot| {
                let texture = textures.get(slot).and_then(|t| t.as_ref());
                let mut m = ViewMaterial::untextured(
                    texture
                        .map(|t| t.name.clone())
                        .unwrap_or_else(|| format!("Slot {slot}")),
                    slot,
                );
                if let Some(image) = texture.and_then(ViewImage::from_ir) {
                    m.base_color = [1.0; 4];
                    m.texture = Some(Arc::new(image));
                }
                // Legacy UE1/UE2 flags: UTexture (`masked`, `alpha_texture`) and poly_flags
                // (`PF_Masked = 0x2`, `PF_Translucent = 0x4`, `PF_Modulated = 0x40`,
                // `PF_AlphaBlend = 0x20000`, `PF_Unlit = 0x400000`).
                let poly_flags = mesh
                    .materials
                    .get(slot)
                    .map(|mat| mat.poly_flags)
                    .unwrap_or(0);
                let blend_mode = legacy_blend_mode(texture, poly_flags);
                m.blend_mode = blend_mode;
                m.masked = blend_mode == BlendMode::Masked;
                m.unlit = poly_flags & PF_UNLIT != 0;
                m
            })
            .collect();

        let sections = if mesh.sections.is_empty() {
            vec![ViewSection {
                material: 0,
                first_index: 0,
                index_count: mesh.indices.len() as u32,
            }]
        } else {
            mesh.sections
                .iter()
                .map(|s| ViewSection {
                    material: s.material_index.max(0) as usize,
                    first_index: s.first_index,
                    index_count: s.index_count,
                })
                .collect()
        };

        let bones = bind_positions(&mesh.skeleton)
            .into_iter()
            .zip(&mesh.skeleton.bones)
            .map(|(position, b)| ViewBone {
                name: b.name.clone(),
                parent: (b.parent >= 0).then_some(b.parent as usize),
                position,
            })
            .collect();

        let mut out = ViewMesh {
            name: mesh.name.clone(),
            kind,
            game: None,
            source: source.into(),
            meters_per_unit: gltf_scale_to_m(
                mesh.meters_per_uu,
                mesh.legacy_placement.as_ref(),
                ExportScaleMode::Physical,
            ),
            positions,
            normals,
            uvs,
            indices: mesh.indices.clone(),
            sections,
            materials,
            bones,
            animation_names: Vec::new(),
            morph_target_count: mesh.morph_targets.len(),
            skin: None,
            spawns: Vec::new(),
        };
        out.repair_normals();
        out
    }

    /// Apply resolved `IrMaterial` + `IrTexture` metadata (blend mode, alpha cutoff,
    /// unlit, base tint, and composited textures) onto this mesh's material slots.
    pub fn apply_ir_materials(
        &mut self,
        materials: &[Option<IrMaterial>],
        textures: &[Option<IrTexture>],
    ) {
        for (slot, ir_opt) in materials.iter().enumerate() {
            let Some(vm) = self.materials.get_mut(slot) else {
                continue;
            };
            if let Some(tex) = textures.get(slot).and_then(|t| t.as_ref()) {
                if let Some(img) = ViewImage::from_ir(tex) {
                    vm.base_color = [1.0; 4];
                    vm.texture = Some(Arc::new(img));
                }
            }
            if let Some(ir_mat) = ir_opt {
                if !ir_mat.name.is_empty() {
                    vm.name = ir_mat.name.clone();
                }
                if vm.texture.is_some() || ir_mat.base_color_tint != [1.0; 4] {
                    vm.base_color = ir_mat.base_color_tint;
                }
                vm.blend_mode = ir_mat.blend_mode;
                vm.masked = ir_mat.blend_mode == BlendMode::Masked;
                vm.alpha_cutoff = ir_mat.alpha_cutoff;
                vm.unlit = ir_mat.unlit;
                if (ir_mat.roughness - 0.8).abs() > 1e-4 {
                    vm.surface.roughness = ir_mat.roughness.clamp(0.04, 1.0);
                }
                if ir_mat.metallic > 0.0 {
                    vm.surface.metallic = ir_mat.metallic.clamp(0.0, 1.0);
                }
                // Legacy unlit materials may carry a synthetic emission tint for export.
                // Their base already provides the visible colour in the viewer.
                if !ir_mat.unlit
                    && ir_mat.emissive_color[..3] != [0.0; 3]
                    && vm.surface.emissive == [0.0; 3]
                {
                    vm.surface.emissive = [
                        ir_mat.emissive_color[0],
                        ir_mat.emissive_color[1],
                        ir_mat.emissive_color[2],
                    ];
                }
            }
        }
    }

    /// Per-slot env-map reflections, as a converted UE2 closure carries them.
    pub fn apply_reflections(&mut self, reflections: &[Option<IrReflection>]) {
        for (vm, r) in self.materials.iter_mut().zip(reflections) {
            let Some(r) = r else { continue };
            if let (Some(env), Some(mask)) =
                (ViewImage::from_ir(&r.env), ViewImage::from_ir(&r.mask))
            {
                vm.surface.reflection = Some(Arc::new(env));
                vm.surface.reflection_mask = Some(Arc::new(mask));
            }
        }
    }

    /// Per-slot normal maps (glTF convention) and glow maps, as a
    /// converted closure carries them. A glow map takes its colour from the
    /// slot material's `emissive_color`.
    pub fn apply_slot_maps(
        &mut self,
        materials: &[Option<IrMaterial>],
        normals: &[Option<IrTexture>],
        glow: &[Option<IrTexture>],
    ) {
        for (slot, vm) in self.materials.iter_mut().enumerate() {
            if let Some(img) = normals
                .get(slot)
                .and_then(Option::as_ref)
                .and_then(ViewImage::from_ir)
            {
                vm.normal_map = Some(Arc::new(img));
            }
            if let Some(img) = glow
                .get(slot)
                .and_then(Option::as_ref)
                .and_then(ViewImage::from_ir)
            {
                vm.surface.emissive = match materials.get(slot) {
                    Some(Some(m)) if m.emissive_color[..3] != [0.0; 3] => [
                        m.emissive_color[0],
                        m.emissive_color[1],
                        m.emissive_color[2],
                    ],
                    _ => [1.0; 3],
                };
                vm.surface.emissive_map = Some(Arc::new(img));
            }
        }
    }

    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    /// Axis-aligned bounds `(min, max)` over vertices and bones.
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        let span = |points: &mut dyn Iterator<Item = Vec3>| {
            let first = points.next()?;
            Some(points.fold((first, first), |(lo, hi), p| (lo.min(p), hi.max(p))))
        };
        let verts = span(&mut self.positions.iter().map(|p| Vec3::from(*p)));
        let all = span(
            &mut self
                .positions
                .iter()
                .map(|p| Vec3::from(*p))
                .chain(self.bones.iter().map(|b| b.position)),
        )?;
        // An attachment skinned to a full-body skeleton (a separate head):
        // its own geometry is the subject, not the bones it never uses.
        match verts {
            Some(v) if (v.1 - v.0).max_element() < 0.5 * (all.1 - all.0).max_element() => Some(v),
            _ => Some(all),
        }
    }

    /// Bounds to frame the camera on. For maps, far outliers such as a sky
    /// dome or a distant skybox room are left out: the box spanning the
    /// middle 90% of vertices on each axis, grown by half its size, clips the
    /// full bounds.
    pub fn frame_bounds(&self) -> Option<(Vec3, Vec3)> {
        let (lo, hi) = self.bounds()?;
        if self.kind != AssetKind::Map || self.positions.len() < 64 {
            return Some((lo, hi));
        }
        let step = (self.positions.len() / 200_000).max(1);
        let mut core_lo = Vec3::ZERO;
        let mut core_hi = Vec3::ZERO;
        for axis in 0..3 {
            let mut v: Vec<f32> = self
                .positions
                .iter()
                .step_by(step)
                .map(|p| p[axis])
                .filter(|x| x.is_finite())
                .collect();
            if v.len() < 2 {
                return Some((lo, hi));
            }
            v.sort_by(f32::total_cmp);
            let at = |q: f32| v[((v.len() - 1) as f32 * q).round() as usize];
            let (a, b) = (at(0.05), at(0.95));
            let pad = (b - a) * 0.5;
            core_lo[axis] = a - pad;
            core_hi[axis] = b + pad;
        }
        let (flo, fhi) = (lo.max(core_lo), hi.min(core_hi));
        if flo.cmple(fhi).all() {
            Some((flo, fhi))
        } else {
            Some((lo, hi))
        }
    }

    // glTF joint defaults need not match the inverse bind matrices.
    fn default_pose(&self) -> Option<Arc<Pose>> {
        if self.kind != AssetKind::Gltf {
            return None;
        }
        let (pose, _) = self
            .skin
            .as_ref()?
            .pose_layers(&[], &self.positions, &self.normals);
        // Loose enough to ignore the rounding of a rest pose that is the bind.
        let changed =
            |(a, b): (&[f32; 3], &[f32; 3])| !Vec3::from(*a).abs_diff_eq(Vec3::from(*b), 1e-2);
        (pose.positions.iter().zip(&self.positions).any(changed)
            || pose.normals.iter().zip(&self.normals).any(changed))
        .then(|| Arc::new(pose))
    }

    /// Replace missing or degenerate normals with smooth area-weighted ones.
    /// Several legacy readers leave the IR default `(0,0,1)` everywhere.
    pub fn repair_normals(&mut self) {
        let all_default = self.normals.iter().all(|n| *n == [0.0, 0.0, 1.0]);
        let mismatched = self.normals.len() != self.positions.len();
        if !(all_default || mismatched) || self.positions.is_empty() {
            return;
        }
        let mut acc = vec![Vec3::ZERO; self.positions.len()];
        for tri in self.indices.as_chunks::<3>().0 {
            let [a, b, c] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
            if a.max(b).max(c) >= self.positions.len() {
                continue;
            }
            let (pa, pb, pc) = (
                Vec3::from(self.positions[a]),
                Vec3::from(self.positions[b]),
                Vec3::from(self.positions[c]),
            );
            let n = (pb - pa).cross(pc - pa);
            acc[a] += n;
            acc[b] += n;
            acc[c] += n;
        }
        self.normals = acc
            .into_iter()
            .map(|n| n.try_normalize().unwrap_or(Vec3::Z).to_array())
            .collect();
    }
}

/// A mesh placed in the scene. The part mixer adds several of these.
#[derive(Debug, Clone)]
pub struct SceneModel {
    pub mesh: Arc<ViewMesh>,
    /// Model-to-world transform in Unreal space.
    pub transform: Mat4,
    pub visible: bool,
    /// Animated vertices; `None` draws the bind pose.
    pub pose: Option<Arc<Pose>>,
    /// Scenery (a photo-mode map): drawn, but left out of [`Scene::bounds`]
    /// so framing stays on the subject.
    pub backdrop: bool,
}

/// Everything the viewport shows.
#[derive(Debug)]
pub struct Scene {
    id: u64,
    models: Vec<SceneModel>,
    revision: u64,
    pose_revision: u64,
}

impl Default for Scene {
    fn default() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            models: Vec::new(),
            revision: 0,
            pose_revision: 0,
        }
    }
}

impl Clone for Scene {
    fn clone(&self) -> Self {
        // A clone can be edited independently at the same revision.
        Self {
            models: self.models.clone(),
            revision: self.revision,
            pose_revision: self.pose_revision,
            ..Self::default()
        }
    }
}

impl Scene {
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub fn models(&self) -> &[SceneModel] {
        &self.models
    }

    /// Bumped on every edit; the renderer re-uploads when it changes.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Bumped by [`Scene::set_pose`]; cheaper than a full re-upload.
    pub fn pose_revision(&self) -> u64 {
        self.pose_revision
    }

    /// Show model `index` in an animated pose (or back in bind pose).
    pub fn set_pose(&mut self, index: usize, pose: Option<Pose>) {
        if let Some(m) = self.models.get_mut(index) {
            m.pose = pose.map(Arc::new).or_else(|| m.mesh.default_pose());
            self.pose_revision += 1;
        }
    }

    /// Make `pose` the mesh of model `index` itself (for stills): bounds, and
    /// so framing and the floor, then follow the posed body.
    pub fn bake_pose(&mut self, index: usize, pose: Pose) {
        let Some(m) = self.models.get_mut(index) else {
            return;
        };
        let mesh = Arc::make_mut(&mut m.mesh);
        mesh.positions = pose.positions;
        mesh.normals = pose.normals;
        for (bone, p) in mesh.bones.iter_mut().zip(pose.bones) {
            bone.position = p;
        }
        m.pose = None;
        self.revision += 1;
    }

    pub fn clear(&mut self) {
        self.models.clear();
        self.revision += 1;
    }

    /// Replace the scene with a single mesh.
    pub fn set_single(&mut self, mesh: ViewMesh) {
        self.models.clear();
        self.add(mesh, Mat4::IDENTITY);
    }

    /// Add a mesh and return its index.
    pub fn add(&mut self, mesh: ViewMesh, transform: Mat4) -> usize {
        self.add_shared(Arc::new(mesh), transform)
    }

    /// Add shared scenery that framing ignores (see [`SceneModel::backdrop`]).
    pub fn add_backdrop(&mut self, mesh: Arc<ViewMesh>, transform: Mat4) -> usize {
        self.models.push(SceneModel {
            pose: mesh.default_pose(),
            mesh,
            transform,
            visible: true,
            backdrop: true,
        });
        self.revision += 1;
        self.models.len() - 1
    }

    /// Add a mesh that other models (or the caller) also hold.
    pub fn add_shared(&mut self, mesh: Arc<ViewMesh>, transform: Mat4) -> usize {
        self.models.push(SceneModel {
            pose: mesh.default_pose(),
            mesh,
            transform,
            visible: true,
            backdrop: false,
        });
        self.revision += 1;
        self.models.len() - 1
    }

    pub fn set_visible(&mut self, index: usize, visible: bool) {
        if let Some(m) = self.models.get_mut(index) {
            if m.visible != visible {
                m.visible = visible;
                self.revision += 1;
            }
        }
    }

    pub fn set_transform(&mut self, index: usize, transform: Mat4) {
        if let Some(m) = self.models.get_mut(index) {
            m.transform = transform;
            self.revision += 1;
        }
    }

    /// Move a model without a full re-upload (animation-rate motion): the
    /// renderer rewrites only that model's transform.
    pub fn move_model(&mut self, index: usize, transform: Mat4) {
        if let Some(m) = self.models.get_mut(index) {
            if m.transform != transform {
                m.transform = transform;
                self.pose_revision += 1;
            }
        }
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.models.len() {
            self.models.remove(index);
            self.revision += 1;
        }
    }

    /// Replace one material slot on model `model_index`, cloning the mesh only
    /// if it is shared. Returns `false` when the model or slot is out of range.
    pub fn set_material(
        &mut self,
        model_index: usize,
        slot: usize,
        material: ViewMaterial,
    ) -> bool {
        self.update_material(model_index, slot, |m| *m = material)
    }

    /// Mutate one material slot on model `model_index` in place (copy-on-write
    /// if the mesh is shared) and bump `revision` so the GPU re-uploads it.
    pub fn update_material<F: FnOnce(&mut ViewMaterial)>(
        &mut self,
        model_index: usize,
        slot: usize,
        f: F,
    ) -> bool {
        let Some(model) = self.models.get_mut(model_index) else {
            return false;
        };
        if slot >= model.mesh.materials.len() {
            return false;
        }
        f(&mut Arc::make_mut(&mut model.mesh).materials[slot]);
        self.revision += 1;
        true
    }

    /// World-space bounds of the visible models.
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        self.bounds_with(ViewMesh::bounds)
    }

    /// Bounds for framing the camera: like [`Scene::bounds`], but maps leave
    /// out far sky domes and skybox rooms ([`ViewMesh::frame_bounds`]).
    pub fn frame_bounds(&self) -> Option<(Vec3, Vec3)> {
        self.bounds_with(ViewMesh::frame_bounds)
    }

    fn bounds_with(
        &self,
        mesh_bounds: fn(&ViewMesh) -> Option<(Vec3, Vec3)>,
    ) -> Option<(Vec3, Vec3)> {
        self.models
            .iter()
            .filter(|m| m.visible && !m.backdrop)
            .filter_map(|m| {
                let (lo, hi) = match (&m.pose, &m.mesh.skin) {
                    // A glTF without clips stands in its rest pose, not its bind.
                    (Some(pose), Some(skin))
                        if m.mesh.kind == AssetKind::Gltf && skin.animations.is_empty() =>
                    {
                        pose.positions.iter().map(|p| Vec3::from(*p)).fold(
                            None,
                            |acc: Option<(Vec3, Vec3)>, p| {
                                Some(acc.map_or((p, p), |(a, b)| (a.min(p), b.max(p))))
                            },
                        )?
                    }
                    _ => mesh_bounds(&m.mesh)?,
                };
                let corners = (0..8).map(|i| {
                    Vec3::new(
                        if i & 1 == 0 { lo.x } else { hi.x },
                        if i & 2 == 0 { lo.y } else { hi.y },
                        if i & 4 == 0 { lo.z } else { hi.z },
                    )
                });
                corners.map(|c| m.transform.transform_point3(c)).fold(
                    None,
                    |acc: Option<(Vec3, Vec3)>, p| {
                        Some(acc.map_or((p, p), |(a, b)| (a.min(p), b.max(p))))
                    },
                )
            })
            .reduce(|(a0, a1), (b0, b1)| (a0.min(b0), a1.max(b1)))
    }
}

/// Model-space bind positions from the Standard IR hierarchy.
pub(crate) fn bind_positions(skeleton: &unrealizer_core::ir::IrSkeleton) -> Vec<Vec3> {
    skeleton
        .global_bind_matrices()
        .into_iter()
        .map(|m| Vec3::new(m[12], m[13], m[14]))
        .collect()
}

/// A distinct, muted colour per material slot (UE "material ID" style).
pub fn slot_color(slot: usize) -> [f32; 4] {
    const PALETTE: [[f32; 3]; 8] = [
        [0.72, 0.72, 0.72],
        [0.85, 0.55, 0.30],
        [0.38, 0.62, 0.86],
        [0.55, 0.78, 0.42],
        [0.80, 0.45, 0.65],
        [0.85, 0.78, 0.38],
        [0.45, 0.75, 0.75],
        [0.65, 0.52, 0.85],
    ];
    let c = PALETTE[slot % PALETTE.len()];
    [c[0], c[1], c[2], 1.0]
}

#[cfg(test)]
mod tests {
    use super::*;
    use unrealizer_core::ir::{IrBone, IrMeshSection, IrVertex};

    #[test]
    fn independent_scenes_and_clones_have_distinct_ids_at_the_same_revision() {
        let mut a = Scene::default();
        let mut b = Scene::default();
        a.set_single(point_mesh(AssetKind::StaticMesh, vec![[0.0; 3]]));
        b.set_single(point_mesh(AssetKind::StaticMesh, vec![[1.0; 3]]));
        let copy = a.clone();
        assert_eq!(a.revision(), b.revision());
        assert_eq!(a.revision(), copy.revision());
        assert_ne!(a.id(), b.id());
        assert_ne!(a.id(), copy.id());
    }

    fn point_mesh(kind: AssetKind, positions: Vec<[f32; 3]>) -> ViewMesh {
        ViewMesh {
            name: "m".into(),
            kind,
            game: None,
            source: String::new(),
            meters_per_unit: 0.01,
            normals: vec![[0.0, 0.0, 1.0]; positions.len()],
            uvs: vec![[0.0; 2]; positions.len()],
            positions,
            indices: Vec::new(),
            sections: Vec::new(),
            materials: Vec::new(),
            bones: Vec::new(),
            animation_names: Vec::new(),
            morph_target_count: 0,
            skin: None,
            spawns: Vec::new(),
        }
    }

    #[test]
    fn map_framing_leaves_out_a_far_sky_dome() {
        // A 2000-unit arena with a few far sky-dome vertices.
        let mut pts: Vec<[f32; 3]> = (0..2000)
            .map(|i| {
                let f = i as f32;
                [
                    (f * 7.0) % 2000.0 - 1000.0,
                    (f * 13.0) % 2000.0 - 1000.0,
                    (f * 3.0) % 500.0,
                ]
            })
            .collect();
        for i in 0..40 {
            let a = i as f32 * 0.157;
            pts.push([a.cos() * 200_000.0, a.sin() * 200_000.0, 50_000.0]);
        }
        let map = point_mesh(AssetKind::Map, pts.clone());
        let (lo, hi) = map.frame_bounds().unwrap();
        assert!(hi.x < 3000.0 && lo.x > -3000.0, "{lo} {hi}");
        assert!(hi.z < 2000.0, "{hi}");
        // Full bounds still include the dome, and non-maps frame everything.
        assert!(map.bounds().unwrap().1.x > 100_000.0);
        let mesh = point_mesh(AssetKind::StaticMesh, pts);
        assert!(mesh.frame_bounds().unwrap().1.x > 100_000.0);
    }

    fn triangle_mesh() -> IrSkeletalMesh {
        let mut mesh = IrSkeletalMesh::new("Tri");
        mesh.add_vertex(IrVertex::new([0.0, 0.0, 0.0], [0.0, 0.0]));
        mesh.add_vertex(IrVertex::new([10.0, 0.0, 0.0], [1.0, 0.0]));
        mesh.add_vertex(IrVertex::new([0.0, 10.0, 0.0], [0.0, 1.0]));
        mesh.indices = vec![0, 1, 2];
        mesh.sections.push(IrMeshSection {
            material_index: 1,
            first_index: 0,
            index_count: 3,
        });
        let mut root = IrBone::new("Root", -1);
        root.bind_translation = [0.0, 0.0, 50.0];
        mesh.skeleton.add_bone(root);
        let mut child = IrBone::new("Child", 0);
        child.bind_translation = [0.0, 0.0, 25.0];
        mesh.skeleton.add_bone(child);
        mesh
    }

    #[test]
    fn from_ir_resolves_bones_to_model_space() {
        let view = ViewMesh::from_ir(&triangle_mesh(), AssetKind::Character, "test", &[]);
        assert_eq!(view.bones.len(), 2);
        assert_eq!(view.bones[1].parent, Some(0));
        assert_eq!(view.bones[1].position, Vec3::new(0.0, 0.0, 75.0));
    }

    #[test]
    fn from_ir_creates_a_material_per_referenced_slot() {
        let view = ViewMesh::from_ir(&triangle_mesh(), AssetKind::Character, "test", &[]);
        assert_eq!(view.materials.len(), 2);
        assert_eq!(view.sections[0].material, 1);
    }

    #[test]
    fn default_normals_are_rebuilt_from_faces() {
        let view = ViewMesh::from_ir(&triangle_mesh(), AssetKind::StaticMesh, "test", &[]);
        for n in &view.normals {
            assert!((Vec3::from(*n) - Vec3::Z).length() < 1e-5);
        }
        // Flip winding: normals must follow.
        let mut mesh = triangle_mesh();
        mesh.indices = vec![0, 2, 1];
        let view = ViewMesh::from_ir(&mesh, AssetKind::StaticMesh, "test", &[]);
        assert!((Vec3::from(view.normals[0]) + Vec3::Z).length() < 1e-5);
    }

    #[test]
    fn scene_bounds_follow_transforms_and_visibility() {
        let mut scene = Scene::default();
        let view = ViewMesh::from_ir(&triangle_mesh(), AssetKind::Character, "test", &[]);
        let a = scene.add(view.clone(), Mat4::IDENTITY);
        let b = scene.add(view, Mat4::from_translation(Vec3::new(100.0, 0.0, 0.0)));
        let (_, hi) = scene.bounds().unwrap();
        assert_eq!(hi.x, 110.0);
        let rev = scene.revision();
        scene.set_visible(b, false);
        assert!(scene.revision() > rev);
        let (_, hi) = scene.bounds().unwrap();
        assert_eq!(hi.x, 10.0);
        scene.remove(a);
        assert_eq!(scene.models().len(), 1);
    }

    #[test]
    fn baked_pose_moves_the_bounds() {
        let mut scene = Scene::default();
        let view = ViewMesh::from_ir(&triangle_mesh(), AssetKind::Character, "test", &[]);
        let n = view.positions.len();
        scene.add(view, Mat4::IDENTITY);
        scene.set_pose(0, None);
        let rev = scene.revision();
        scene.bake_pose(
            0,
            Pose {
                positions: vec![[0.0, 0.0, 500.0]; n],
                normals: vec![[0.0, 0.0, 1.0]; n],
                bones: Vec::new(),
            },
        );
        assert!(scene.revision() > rev);
        assert!(scene.models()[0].pose.is_none());
        let model = &scene.models()[0];
        assert!(model.mesh.positions.iter().all(|p| p[2] == 500.0));
        assert_eq!(scene.bounds().unwrap().1.z, 500.0);
    }

    #[test]
    fn apply_ir_materials_sets_blend_cutoff_and_unlit() {
        let mut view = ViewMesh::from_ir(&triangle_mesh(), AssetKind::StaticMesh, "test", &[]);
        let mut mat = IrMaterial::new("LeafShader");
        mat.blend_mode = BlendMode::Masked;
        mat.alpha_cutoff = 0.25;
        mat.unlit = true;
        mat.base_color_tint = [0.5, 0.8, 0.5, 1.0];

        view.apply_ir_materials(&[None, Some(mat)], &[None, None]);
        let vm = &view.materials[1];
        assert_eq!(vm.name, "LeafShader");
        assert_eq!(vm.blend_mode, BlendMode::Masked);
        assert!(vm.masked);
        assert!((vm.alpha_cutoff - 0.25).abs() < 1e-6);
        assert!(vm.unlit);
        assert_eq!(vm.base_color, [0.5, 0.8, 0.5, 1.0]);
    }

    #[test]
    fn from_ir_classifies_alpha_texture_cutoff_vs_translucent() {
        use unrealizer_core::ir::{IrMeshMaterial, IrTexture, IrTextureMip};

        let make_tex = |pixels: &[[u8; 4]], alpha_texture: bool| {
            let mut t = IrTexture::new("Skin");
            t.alpha_texture = alpha_texture;
            let flat: Vec<u8> = pixels.iter().flatten().copied().collect();
            t.push_mip(IrTextureMip::new(pixels.len() as u32, 1, flat).unwrap())
                .unwrap();
            t
        };

        let mut mesh = triangle_mesh();
        mesh.materials = vec![IrMeshMaterial::default(); 2];

        let all_opaque = make_tex(&[[10, 20, 30, 255]; 4], true);
        let view_opaque = ViewMesh::from_ir(
            &mesh,
            AssetKind::Character,
            "test",
            &[None, Some(all_opaque)],
        );
        assert_eq!(view_opaque.materials[1].blend_mode, BlendMode::Opaque);
        assert!(!view_opaque.materials[1].masked);

        let cutout = make_tex(&[[10, 20, 30, 255], [10, 20, 30, 255], [0, 0, 0, 0]], true);
        let view_cutout =
            ViewMesh::from_ir(&mesh, AssetKind::Character, "test", &[None, Some(cutout)]);
        assert_eq!(view_cutout.materials[1].blend_mode, BlendMode::Masked);
        assert!(view_cutout.materials[1].masked);

        let ghost = make_tex(&[[0, 200, 100, 56], [0, 0, 0, 0]], true);
        let view_ghost =
            ViewMesh::from_ir(&mesh, AssetKind::Character, "test", &[None, Some(ghost)]);
        assert_eq!(view_ghost.materials[1].blend_mode, BlendMode::Translucent);
        assert!(!view_ghost.materials[1].masked);

        // Viewer matches translate_legacy_to_pbr when PF_TRANSLUCENT / PF_ALPHA_BLEND clash with masked.
        use unrealizer_core::ir::material::{
            translate_legacy_to_pbr, PF_ALPHA_BLEND, PF_MASKED, PF_TRANSLUCENT,
        };
        let mut masked_tex = make_tex(&[[10, 20, 30, 255]; 4], false);
        masked_tex.masked = true;
        mesh.materials[1].poly_flags = PF_TRANSLUCENT;
        let view_clash = ViewMesh::from_ir(
            &mesh,
            AssetKind::Character,
            "test",
            &[None, Some(masked_tex.clone())],
        );
        let core_clash = translate_legacy_to_pbr(
            "Skin",
            Some(masked_tex.clone()),
            None,
            None,
            PF_TRANSLUCENT,
            false,
        );
        assert_eq!(view_clash.materials[1].blend_mode, core_clash.blend_mode);
        assert_eq!(view_clash.materials[1].blend_mode, BlendMode::Translucent);

        mesh.materials[1].poly_flags = PF_ALPHA_BLEND | PF_MASKED;
        let view_ab = ViewMesh::from_ir(
            &mesh,
            AssetKind::Character,
            "test",
            &[None, Some(masked_tex)],
        );
        assert_eq!(view_ab.materials[1].blend_mode, BlendMode::Translucent);
    }

    #[test]
    fn set_and_update_material_bump_revision_and_preserve_shared_meshes() {
        let mut scene = Scene::default();
        let view = Arc::new(ViewMesh::from_ir(
            &triangle_mesh(),
            AssetKind::Character,
            "test",
            &[],
        ));
        let a = scene.add_shared(Arc::clone(&view), Mat4::IDENTITY);
        let b = scene.add_shared(Arc::clone(&view), Mat4::IDENTITY);
        let rev0 = scene.revision();

        assert!(!scene.set_material(99, 0, ViewMaterial::untextured("Nope", 0)));
        assert!(!scene.set_material(a, 99, ViewMaterial::untextured("Nope", 0)));
        assert!(!scene.update_material(a, 99, |m| m.unlit = true));
        assert_eq!(scene.revision(), rev0);

        let mut replacement = ViewMaterial::untextured("CustomSkin", 1);
        replacement.blend_mode = BlendMode::Masked;
        replacement.masked = true;
        assert!(scene.set_material(a, 1, replacement));
        let rev1 = scene.revision();
        assert!(rev1 > rev0);
        assert_eq!(scene.models()[a].mesh.materials[1].name, "CustomSkin");
        assert!(scene.models()[a].mesh.materials[1].masked);
        assert_ne!(scene.models()[b].mesh.materials[1].name, "CustomSkin");

        assert!(scene.update_material(b, 0, |m| {
            m.unlit = true;
            m.base_color = [0.25, 0.5, 0.75, 1.0];
        }));
        assert!(scene.revision() > rev1);
        assert!(scene.models()[b].mesh.materials[0].unlit);
        assert_eq!(
            scene.models()[b].mesh.materials[0].base_color,
            [0.25, 0.5, 0.75, 1.0]
        );
        assert!(!scene.models()[a].mesh.materials[0].unlit);
    }

    #[test]
    fn apply_slot_maps_wires_normals_emissive_and_fallback_color() {
        use unrealizer_core::ir::{IrMeshMaterial, IrTextureMip};

        let mut mesh = triangle_mesh();
        mesh.materials = vec![IrMeshMaterial::default(); 2];
        let mut view = ViewMesh::from_ir(&mesh, AssetKind::Character, "test", &[]);
        let mut tex = IrTexture::new("t_map");
        tex.push_mip(IrTextureMip::new(1, 1, vec![255, 255, 255, 255]).unwrap())
            .unwrap();
        let mut mat0 = IrMaterial::new("GlowDefaultColor");
        mat0.emissive_color = [0.0, 0.0, 0.0, 1.0];
        let mut mat1 = IrMaterial::new("GlowExplicitColor");
        mat1.emissive_color = [0.2, 0.8, 1.0, 1.0];
        view.apply_slot_maps(
            &[Some(mat0), Some(mat1)],
            &[Some(tex.clone()), None],
            &[Some(tex.clone()), Some(tex)],
        );
        assert!(view.materials[0].normal_map.is_some());
        assert!(view.materials[0].surface.emissive_map.is_some());
        assert_eq!(view.materials[0].surface.emissive, [1.0, 1.0, 1.0]);
        assert!(view.materials[1].surface.emissive_map.is_some());
        assert_eq!(view.materials[1].surface.emissive, [0.2, 0.8, 1.0]);
    }
}
