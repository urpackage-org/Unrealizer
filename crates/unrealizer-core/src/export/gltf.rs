// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! glTF 2.0 export for characters.
//!
//! Produces a `.gltf` JSON document plus a single `.bin` buffer. Standard IR
//! uses LH Z-up Unreal space. Conversion to RH Y-up glTF maps positions to
//! `(x, z, y) * 0.01` (cm to m) and rotations to `(-x, -z, -y, w)` uniformly
//! for all bones, animation tracks and sockets.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use super::anim_resample::{oversample_rotation_track, MAX_ROTATION_STEP_RAD};
use super::curve_resample::{resample_float_curve, sample_float_curve};
use crate::error::{ParseError, Result};
use crate::ir::animation::{is_identity_scale, IrBoneTrack};
use crate::ir::closure::CharacterClosure;
use crate::ir::material::{BlendMode, IrMaterial};
use crate::ir::math::{compose, mat4_inverse, mat4_mul, IDENTITY};
use crate::ir::scale::{gltf_scale_to_m, ExportScaleMode, METERS_PER_UU_UE45};
use crate::ir::{IrCharacter, IrLevel, IrSkeletalMesh, IrSkeleton, IrTexture, IrTextureMip};

const NEAREST: u32 = 9728;
const LINEAR: u32 = 9729;
const LINEAR_MIPMAP_LINEAR: u32 = 9987;
const REPEAT: u32 = 10497;

const FLOAT: u32 = 5126;
const UNSIGNED_SHORT: u32 = 5123;
const UNSIGNED_INT: u32 = 5125;
const ARRAY_BUFFER: u32 = 34962;
const ELEMENT_ARRAY_BUFFER: u32 = 34963;

thread_local! {
    static DEFAULT_SCALE: std::cell::Cell<ExportScaleMode> = const { std::cell::Cell::new(ExportScaleMode::Physical) };
}

/// The scale selected by the current `with_default_scale` scope.
pub fn default_scale_mode() -> ExportScaleMode {
    DEFAULT_SCALE.get()
}

/// Scope the scale of synchronous map and textured closure writers that use
/// the original export APIs. Explicit scale arguments always take precedence.
pub fn with_default_scale<T>(mode: ExportScaleMode, write: impl FnOnce() -> T) -> T {
    struct Restore(ExportScaleMode);
    impl Drop for Restore {
        fn drop(&mut self) {
            DEFAULT_SCALE.set(self.0);
        }
    }
    let _restore = Restore(DEFAULT_SCALE.replace(mode));
    write()
}

/// `track` without the keys glTF forbids: times must be finite, not negative
/// and strictly rising. Repeated or damaged keys must not cost the whole export.
fn rising_keys(track: &IrBoneTrack) -> Cow<'_, IrBoneTrack> {
    let mut last = None;
    let keep: Vec<usize> = (0..track.times.len())
        .filter(|&i| {
            let t = track.times[i];
            let ok = t.is_finite() && t >= 0.0 && last.is_none_or(|l| t > l);
            if ok {
                last = Some(t);
            }
            ok
        })
        .collect();
    if keep.len() == track.times.len() {
        return Cow::Borrowed(track);
    }
    fn pick<T: Copy>(keys: &[T], keep: &[usize]) -> Vec<T> {
        keep.iter().filter_map(|&i| keys.get(i).copied()).collect()
    }
    Cow::Owned(IrBoneTrack {
        bone: track.bone,
        times: pick(&track.times, &keep),
        rotations: pick(&track.rotations, &keep),
        translations: pick(&track.translations, &keep),
        scales: pick(&track.scales, &keep),
    })
}

/// A finished glTF document: JSON text + binary payload.
#[derive(Debug, Clone)]
pub struct GltfDocument {
    pub json: String,
    pub bin: Vec<u8>,
    /// Number of vertices/indices/bones, for tests and reporting.
    pub stats: GltfStats,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GltfStats {
    pub vertex_count: usize,
    pub index_count: usize,
    pub bone_count: usize,
    pub animation_count: usize,
    /// Vertices reduced to four distinct positive joint weights.
    pub reduced_vertices: usize,
    /// Largest fraction of a vertex's weight discarded before renormalization.
    pub max_dropped_weight: f64,
}

impl GltfStats {
    pub fn skin_loss_message(&self) -> Option<String> {
        (self.reduced_vertices > 0).then(|| format!(
            "glTF kept four joint weights on {} of {} vertices. Maximum discarded weight was {:.4}%.",
            self.reduced_vertices, self.vertex_count, self.max_dropped_weight * 100.0
        ))
    }
}

/// Export a character as glTF 2.0. `bin_uri` is the `.bin` file name written
/// into the JSON (the caller writes `GltfDocument::bin` there).
pub fn export_character(character: &IrCharacter, bin_uri: &str) -> Result<GltfDocument> {
    export_character_with_scale(character, bin_uri, ExportScaleMode::Physical)
}

pub fn export_character_with_scale(
    character: &IrCharacter,
    bin_uri: &str,
    scale_mode: ExportScaleMode,
) -> Result<GltfDocument> {
    let (doc, stats) = build_character_document(character, bin_uri, scale_mode)?;
    Ok(doc.finish(stats))
}

/// Export a character as a self-contained binary glTF 2.0 (`.glb`) payload.
pub fn export_character_glb(character: &IrCharacter) -> Result<Vec<u8>> {
    export_character_glb_with_scale(character, ExportScaleMode::Physical)
}

pub fn export_character_glb_with_scale(
    character: &IrCharacter,
    scale_mode: ExportScaleMode,
) -> Result<Vec<u8>> {
    let (doc, stats) = build_character_document(character, "", scale_mode)?;
    let finished = doc.finish_with(stats, false);
    Ok(pack_glb(finished.json.as_bytes(), &finished.bin))
}

/// Export a resolved character closure as glTF 2.0: the same document as
/// [`export_character`] plus one material per mesh slot (named from
/// `closure.materials`) and images/textures for resolved slot textures,
/// referencing `<texture_dir>/<TexName>.png`.
pub fn export_closure(
    closure: &CharacterClosure,
    bin_uri: &str,
    texture_dir: &str,
) -> Result<GltfDocument> {
    export_closure_with_scale(closure, bin_uri, texture_dir, default_scale_mode())
}

pub fn export_closure_with_scale(
    closure: &CharacterClosure,
    bin_uri: &str,
    texture_dir: &str,
    scale_mode: ExportScaleMode,
) -> Result<GltfDocument> {
    let (mut doc, stats) = build_character_document(&closure.character, bin_uri, scale_mode)?;
    doc.add_slot_materials(
        &closure.materials,
        &closure.textures,
        &closure.normal_textures,
        &closure.emissive_textures,
        &[],
        texture_dir,
    )?;
    Ok(doc.finish(stats))
}

/// Sanitize a texture/asset/sound name into a single safe filename stem with no
/// path separators, drive letters, Windows-illegal or DOS-reserved names,
/// URI-unsafe delimiters (`#`, `?`, `%`, whitespace), control characters, or
/// `.` / `..` segments.
pub fn sanitize_file_stem(name: &str, fallback: &str) -> String {
    let mut cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | '\0' | ':' | '#' | '?' | '%' | '<' | '>' | '"' | '|' | '*' => '_',
            _ if c.is_control() || c.is_whitespace() => '_',
            _ => c,
        })
        .collect();
    while cleaned.contains("..") {
        cleaned = cleaned.replace("..", "_");
    }
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        return fallback.to_string();
    }
    windows_safe_stem(trimmed)
}

/// `stem` as a name Windows can open: it drops dots at the end and refuses
/// device names such as `CON` and `nul.txt`.
pub fn windows_safe_stem(stem: &str) -> String {
    let stem = stem.trim_end_matches('.');
    if is_windows_reserved_name(stem.split('.').next().unwrap_or("")) {
        format!("_{stem}")
    } else {
        stem.to_string()
    }
}

fn is_windows_reserved_name(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || matches!(
            upper.as_bytes(),
            [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9']
        )
}

/// Sanitize a texture name into a safe filename stem (`texture` fallback).
pub fn safe_texture_file_stem(name: &str) -> String {
    sanitize_file_stem(name, "texture")
}

/// Deterministic, case-insensitive PNG filename allocator shared by glTF writers
/// and callers writing PNG files to disk.
#[derive(Debug, Default)]
pub struct TextureFileAllocator {
    by_name: HashMap<String, String>,
    used_stems: std::collections::HashSet<String>,
}

struct SlotImages<'a> {
    files: Vec<(String, &'a IrTexture)>,
    // Per material, in base, normal, emissive, metallic-roughness order.
    indices: Vec<[Option<u32>; 4]>,
}

impl TextureFileAllocator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Return `(file_name, is_new)` for `tex_name`, disambiguating
    /// case-insensitive stem collisions with `_{n}.png` in call order.
    pub fn file_name_for(&mut self, tex_name: &str) -> (String, bool) {
        if let Some(existing) = self.by_name.get(tex_name) {
            return (existing.clone(), false);
        }
        let file_name = self.fresh_file_name(tex_name);
        self.by_name.insert(tex_name.to_string(), file_name.clone());
        (file_name, true)
    }

    fn fresh_file_name(&mut self, tex_name: &str) -> String {
        let base = safe_texture_file_stem(tex_name);
        let mut stem = base.clone();
        let mut suffix = 1usize;
        while !self.used_stems.insert(stem.to_lowercase().to_uppercase()) {
            stem = format!("{base}_{suffix}");
            suffix += 1;
        }
        format!("{stem}.png")
    }

    /// Collect unique `(file_name, texture)` pairs in the exact slot traversal
    /// order used by glTF material generation (`0..slot_count`, base then normal).
    pub fn alloc_slot_textures<'a>(
        &mut self,
        slot_count: usize,
        slot_textures: &'a [Option<IrTexture>],
        slot_normals: &'a [Option<IrTexture>],
    ) -> Vec<(String, &'a IrTexture)> {
        self.alloc_slot_maps(slot_count, slot_textures, slot_normals, &[])
    }

    /// [`Self::alloc_slot_textures`] plus glow maps (base, normal, emissive).
    pub fn alloc_slot_maps<'a>(
        &mut self,
        slot_count: usize,
        slot_textures: &'a [Option<IrTexture>],
        slot_normals: &'a [Option<IrTexture>],
        slot_emissive: &'a [Option<IrTexture>],
    ) -> Vec<(String, &'a IrTexture)> {
        self.alloc_slot_pbr_maps(slot_count, slot_textures, slot_normals, slot_emissive, &[])
    }

    /// Collect all maps in the order used by [`export_mesh_with_pbr_maps`].
    pub fn alloc_slot_pbr_maps<'a>(
        &mut self,
        slot_count: usize,
        slot_textures: &'a [Option<IrTexture>],
        slot_normals: &'a [Option<IrTexture>],
        slot_emissive: &'a [Option<IrTexture>],
        slot_metal_rough: &'a [Option<IrTexture>],
    ) -> Vec<(String, &'a IrTexture)> {
        self.slot_images(
            slot_count,
            slot_textures,
            slot_normals,
            slot_emissive,
            slot_metal_rough,
        )
        .files
    }

    fn slot_images<'a>(
        &mut self,
        slot_count: usize,
        base: &'a [Option<IrTexture>],
        normal: &'a [Option<IrTexture>],
        emissive: &'a [Option<IrTexture>],
        metal_rough: &'a [Option<IrTexture>],
    ) -> SlotImages<'a> {
        let mut files: Vec<(String, &IrTexture)> = Vec::new();
        let mut indices = Vec::with_capacity(slot_count);
        let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
        for i in 0..slot_count {
            indices.push([base, normal, emissive, metal_rough].map(|maps| {
                let tex = maps.get(i)?.as_ref()?;
                // Compare only namesakes. A short name alone is not an asset ID.
                let candidates = by_name.entry(&tex.name).or_default();
                if let Some(&index) = candidates.iter().find(|&&j| files[j].1 == tex) {
                    return Some(index as u32);
                }
                let name = self.fresh_file_name(&tex.name);
                // Name-only lookups (animation frames) refer to the first
                // allocation. A new batch must never overwrite a prior PNG.
                self.by_name
                    .entry(tex.name.clone())
                    .or_insert_with(|| name.clone());
                let index = files.len();
                candidates.push(index);
                files.push((name, tex));
                Some(index as u32)
            }));
        }
        SlotImages { files, indices }
    }
}

/// Unique `(file_name, texture)` pairs matching [`export_level`] /
/// [`export_level_with_lights`] material image URIs.
pub fn slot_texture_files<'a>(
    slot_count: usize,
    slot_textures: &'a [Option<IrTexture>],
    slot_normals: &'a [Option<IrTexture>],
) -> Vec<(String, &'a IrTexture)> {
    TextureFileAllocator::new().alloc_slot_textures(slot_count, slot_textures, slot_normals)
}

/// The `(file_name, texture)` pairs an `export_closure` caller should write as
/// PNGs into `texture_dir`, deduplicated by name and content and sanitized against
/// path traversal and case-insensitive filename collisions.
pub fn closure_texture_files(closure: &CharacterClosure) -> Vec<(String, &IrTexture)> {
    TextureFileAllocator::new().alloc_slot_maps(
        closure.materials.len(),
        &closure.textures,
        &closure.normal_textures,
        &closure.emissive_textures,
    )
}

fn build_character_document(
    character: &IrCharacter,
    bin_uri: &str,
    scale_mode: ExportScaleMode,
) -> Result<(Document, GltfStats)> {
    let mut doc = Document::for_mesh(bin_uri, &character.mesh, scale_mode);

    // Nodes: 0 = mesh node, 1..=N = bone nodes.
    let bone_count = character.skeleton.bone_count();
    let order = super::bind_order(&character.skeleton)?;
    let joints: Vec<u32> = (1..=bone_count as u32).collect();

    // Mesh data.
    let mut stats = GltfStats {
        vertex_count: character.mesh.vertices.len(),
        index_count: character.mesh.indices.len(),
        bone_count,
        ..Default::default()
    };
    let mesh_index = doc.add_mesh_with_skin(&character.mesh, bone_count, &mut stats)?;

    // Skeleton nodes + inverse bind matrices (computed from the node transforms).
    let children = character.skeleton.child_indices();
    let roots = character.skeleton.root_indices();
    let mut node_translations = vec![[0.0; 3]; bone_count];
    let mut node_rotations = vec![[0.0; 4]; bone_count];
    let mut inverse_bind = Vec::with_capacity(bone_count * 16);

    let mut global = vec![IDENTITY; bone_count];
    for i in order {
        let bone = &character.skeleton.bones[i];
        let translation = transform_position(bone.bind_translation, doc.scale_to_m);
        let rotation = transform_rotation(super::bind_rotation(bone.bind_rotation));
        node_translations[i] = translation;
        node_rotations[i] = rotation;

        let local_gltf = compose(translation, rotation, transform_scale(bone.bind_scale));
        let parent = if bone.parent >= 0 {
            global[bone.parent as usize]
        } else {
            IDENTITY
        };
        global[i] = mat4_mul(parent, local_gltf);
    }
    for matrix in global {
        inverse_bind.extend_from_slice(&mat4_inverse(matrix));
    }

    // Node graph.
    let mut nodes = Vec::with_capacity(bone_count + 1);
    let mesh_children: Vec<u32> = roots.iter().map(|&r| r as u32 + 1).collect();
    // A UE2 RotOrigin tilt stands the model up: the root bones inherit it
    // from this node (a skinned mesh follows its joints, not its own node).
    let upright = character
        .mesh
        .legacy_placement
        .and_then(|p| p.upright_rotator())
        .map(rotator_to_gltf_quat);
    nodes.push(GltfNode {
        name: Some(character.mesh.name.clone()),
        mesh: Some(mesh_index),
        skin: (bone_count > 0).then_some(0),
        children: (!mesh_children.is_empty()).then_some(mesh_children),
        rotation: upright,
        ..Default::default()
    });
    for (i, bone) in character.skeleton.bones.iter().enumerate() {
        let s = transform_scale(bone.bind_scale);
        let kids: Vec<u32> = children[i].iter().map(|&c| c as u32 + 1).collect();
        nodes.push(GltfNode {
            name: Some(bone.name.clone()),
            children: if kids.is_empty() { None } else { Some(kids) },
            translation: Some(node_translations[i]),
            rotation: Some(node_rotations[i]),
            scale: (!is_identity_scale(s)).then_some(s),
            ..Default::default()
        });
    }
    // Sockets use the same local rotation convention as their parent bones.
    for socket in &character.mesh.sockets {
        let index = nodes.len() as u32;
        let Some(bone_node) = nodes.get_mut(socket.bone as usize + 1) else {
            continue;
        };
        bone_node.children.get_or_insert_with(Vec::new).push(index);
        nodes.push(GltfNode {
            name: Some(socket.name.clone()),
            translation: Some(transform_position(socket.translation, doc.scale_to_m)),
            rotation: Some(transform_rotation(socket.rotation)),
            ..Default::default()
        });
    }
    doc.nodes = nodes;

    // Skin.
    if bone_count > 0 {
        let ibm_accessor = doc.add_f32_matrix_accessor(&inverse_bind, bone_count, "MAT4");
        doc.skins.push(GltfSkin {
            inverse_bind_matrices: Some(ibm_accessor),
            skeleton: (roots.len() == 1).then(|| roots[0] as u32 + 1),
            joints,
        });
    }

    // Animations.
    for seq in &character.animations {
        if seq.tracks.is_empty() && seq.curves.is_empty() {
            continue;
        }
        doc.add_animation(seq, &character.skeleton, &character.mesh.morph_targets)?;
    }
    let skeletal_count = doc.animations.len();
    for seq in &character.mesh.morph_sequences {
        doc.add_morph_animation(seq, character.mesh.morph_targets.len(), skeletal_count);
    }

    stats.animation_count = doc.animations.len();
    Ok((doc, stats))
}

/// Export a standalone mesh (static or skinned, no animation) as glTF 2.0.
pub fn export_mesh(mesh: &IrSkeletalMesh, bin_uri: &str) -> Result<GltfDocument> {
    export_mesh_with_scale(mesh, bin_uri, ExportScaleMode::Physical)
}

pub fn export_mesh_with_scale(
    mesh: &IrSkeletalMesh,
    bin_uri: &str,
    scale_mode: ExportScaleMode,
) -> Result<GltfDocument> {
    let mut doc = Document::for_mesh(bin_uri, mesh, scale_mode);
    let mut stats = GltfStats {
        vertex_count: mesh.vertices.len(),
        index_count: mesh.indices.len(),
        bone_count: mesh.skeleton.bone_count(),
        ..Default::default()
    };
    let mesh_index = doc.add_mesh(mesh, &mut stats)?;
    doc.nodes.push(GltfNode {
        name: Some(mesh.name.clone()),
        mesh: Some(mesh_index),
        ..Default::default()
    });
    Ok(doc.finish(stats))
}

/// Export a standalone mesh (static or posed) with explicit per-slot materials
/// and textures as glTF 2.0, referencing `<texture_dir>/<TexName>.png`.
#[allow(clippy::too_many_arguments)]
pub fn export_mesh_with_materials(
    mesh: &IrSkeletalMesh,
    slot_materials: &[Option<IrMaterial>],
    slot_textures: &[Option<IrTexture>],
    slot_normals: &[Option<IrTexture>],
    slot_emissive: &[Option<IrTexture>],
    bin_uri: &str,
    texture_dir: &str,
) -> Result<GltfDocument> {
    export_mesh_with_pbr_maps(
        mesh,
        slot_materials,
        slot_textures,
        slot_normals,
        slot_emissive,
        &[],
        bin_uri,
        texture_dir,
    )
}

/// Export a mesh with packed glTF metallic and roughness textures.
#[allow(clippy::too_many_arguments)]
pub fn export_mesh_with_pbr_maps(
    mesh: &IrSkeletalMesh,
    slot_materials: &[Option<IrMaterial>],
    slot_textures: &[Option<IrTexture>],
    slot_normals: &[Option<IrTexture>],
    slot_emissive: &[Option<IrTexture>],
    slot_metal_rough: &[Option<IrTexture>],
    bin_uri: &str,
    texture_dir: &str,
) -> Result<GltfDocument> {
    let mut doc = Document::for_mesh(bin_uri, mesh, ExportScaleMode::Physical);
    let mut stats = GltfStats {
        vertex_count: mesh.vertices.len(),
        index_count: mesh.indices.len(),
        bone_count: mesh.skeleton.bone_count(),
        ..Default::default()
    };
    let mesh_index = doc.add_mesh(mesh, &mut stats)?;
    doc.nodes.push(GltfNode {
        name: Some(mesh.name.clone()),
        mesh: Some(mesh_index),
        ..Default::default()
    });
    doc.add_slot_materials(
        slot_materials,
        slot_textures,
        slot_normals,
        slot_emissive,
        slot_metal_rough,
        texture_dir,
    )?;
    Ok(doc.finish(stats))
}

/// Export an unresolved level's BSP, actor transforms and lights. Package
/// references require the resolved meshes and slots accepted by [`export_level`].
pub fn export_level_with_scale(
    level: &IrLevel,
    bin_uri: &str,
    texture_dir: &str,
    scale_mode: ExportScaleMode,
) -> Result<GltfDocument> {
    use crate::ir::level::poly_flags;
    use crate::mapbuild::geometry::{append_polys, dot, newell, Poly};

    let hidden = poly_flags::INVISIBLE | poly_flags::PORTAL | poly_flags::FAKE_BACKDROP;
    let polys: Vec<_> = level
        .bsp
        .iter()
        .filter(|p| p.vertices.len() >= 3 && p.poly_flags & hidden == 0)
        .map(|p| {
            let mut verts = p.vertices.clone();
            if dot(newell(&verts), p.normal) < 0.0 {
                verts.reverse();
            }
            Poly {
                verts,
                normal: p.normal,
                origin: p.base,
                u: p.u_vec,
                v: p.v_vec,
                slot: 0,
            }
        })
        .collect();
    let mut world = IrSkeletalMesh::new("BSP");
    append_polys(&mut world, &polys, &[], [0.0; 3], false);
    let meshes = (!world.indices.is_empty()).then_some(world);
    let actors: Vec<_> = level.actors.iter().cloned().map(|a| (a, None)).collect();
    export_resolved_level_with_scale(
        &level.name,
        meshes.as_slice(),
        &[],
        &actors,
        &level.lights,
        &[],
        &[],
        &[],
        bin_uri,
        texture_dir,
        level.meters_per_uu,
        scale_mode,
    )
}

/// Export a level as one glTF scene: a root `Map` node whose children are one
/// node per entry of `meshes` placed at the origin (index 0 is the world BSP)
/// and one node per actor, carrying the actor's transform and, when the
/// actor draws a mesh, that mesh. Section `material_index` values index the
/// shared `slot_materials` / `slot_textures` lists. Actor class and name go
/// in node `extras`.
#[allow(clippy::too_many_arguments)]
pub fn export_level(
    name: &str,
    world_meshes: &[IrSkeletalMesh],
    placed_meshes: &[IrSkeletalMesh],
    actors: &[(crate::ir::IrActor, Option<usize>)],
    slot_materials: &[Option<IrMaterial>],
    slot_textures: &[Option<IrTexture>],
    slot_normals: &[Option<IrTexture>],
    bin_uri: &str,
    texture_dir: &str,
) -> Result<GltfDocument> {
    export_level_with_lights(
        name,
        world_meshes,
        placed_meshes,
        actors,
        &[],
        slot_materials,
        slot_textures,
        slot_normals,
        bin_uri,
        texture_dir,
    )
}

/// Same as [`export_level`], plus punctual lights emitted via glTF's
/// `KHR_lights_punctual` extension (Point, Spot, Directional).
#[allow(clippy::too_many_arguments)]
pub fn export_level_with_lights(
    name: &str,
    world_meshes: &[IrSkeletalMesh],
    placed_meshes: &[IrSkeletalMesh],
    actors: &[(crate::ir::IrActor, Option<usize>)],
    lights: &[crate::ir::IrLight],
    slot_materials: &[Option<IrMaterial>],
    slot_textures: &[Option<IrTexture>],
    slot_normals: &[Option<IrTexture>],
    bin_uri: &str,
    texture_dir: &str,
) -> Result<GltfDocument> {
    // The original API has no IrLevel. Its world and placed geometry share one unit.
    let meters_per_uu = world_meshes
        .first()
        .or_else(|| placed_meshes.first())
        .map_or(METERS_PER_UU_UE45, |m| m.meters_per_uu);
    export_resolved_level_with_scale(
        name,
        world_meshes,
        placed_meshes,
        actors,
        lights,
        slot_materials,
        slot_textures,
        slot_normals,
        bin_uri,
        texture_dir,
        meters_per_uu,
        default_scale_mode(),
    )
}

/// Export resolved geometry, actors and lights in a common level coordinate system.
#[allow(clippy::too_many_arguments)]
pub fn export_resolved_level_with_scale(
    name: &str,
    world_meshes: &[IrSkeletalMesh],
    placed_meshes: &[IrSkeletalMesh],
    actors: &[(crate::ir::IrActor, Option<usize>)],
    lights: &[crate::ir::IrLight],
    slot_materials: &[Option<IrMaterial>],
    slot_textures: &[Option<IrTexture>],
    slot_normals: &[Option<IrTexture>],
    bin_uri: &str,
    texture_dir: &str,
    meters_per_uu: f32,
    scale_mode: ExportScaleMode,
) -> Result<GltfDocument> {
    export_resolved_level_with_maps(
        name,
        world_meshes,
        placed_meshes,
        actors,
        lights,
        slot_materials,
        slot_textures,
        slot_normals,
        &[],
        bin_uri,
        texture_dir,
        meters_per_uu,
        scale_mode,
    )
}

/// Export resolved level materials with separate glow maps.
#[allow(clippy::too_many_arguments)]
pub fn export_resolved_level_with_maps(
    name: &str,
    world_meshes: &[IrSkeletalMesh],
    placed_meshes: &[IrSkeletalMesh],
    actors: &[(crate::ir::IrActor, Option<usize>)],
    lights: &[crate::ir::IrLight],
    slot_materials: &[Option<IrMaterial>],
    slot_textures: &[Option<IrTexture>],
    slot_normals: &[Option<IrTexture>],
    slot_emissive: &[Option<IrTexture>],
    bin_uri: &str,
    texture_dir: &str,
    meters_per_uu: f32,
    scale_mode: ExportScaleMode,
) -> Result<GltfDocument> {
    use crate::ir::IrLightKind;

    let scale_to_m = gltf_scale_to_m(meters_per_uu, None, scale_mode);
    let mut doc = Document::new(bin_uri, meters_per_uu, scale_mode, scale_to_m);
    doc.nodes.push(GltfNode {
        name: Some(name.to_string()),
        ..Default::default()
    });
    let mut children = Vec::new();
    let mut stats = GltfStats::default();
    for mesh in world_meshes {
        let index = doc.add_mesh(mesh, &mut stats)?;
        stats.vertex_count += mesh.vertices.len();
        stats.index_count += mesh.indices.len();
        children.push(doc.nodes.len() as u32);
        doc.nodes.push(GltfNode {
            name: Some(mesh.name.clone()),
            mesh: Some(index),
            ..Default::default()
        });
    }
    // Count stored geometry once, even when many actors share a mesh.
    let mut placed = Vec::with_capacity(placed_meshes.len());
    for mesh in placed_meshes {
        placed.push(doc.add_mesh(mesh, &mut stats)?);
        stats.vertex_count += mesh.vertices.len();
        stats.index_count += mesh.indices.len();
    }
    for (actor, mesh) in actors {
        let scale = [
            actor.draw_scale * actor.draw_scale3d[0],
            actor.draw_scale * actor.draw_scale3d[2],
            actor.draw_scale * actor.draw_scale3d[1],
        ];
        children.push(doc.nodes.len() as u32);
        doc.nodes.push(GltfNode {
            name: Some(actor.name.clone()),
            mesh: mesh.and_then(|i| placed.get(i).copied()),
            translation: Some(transform_position(actor.location, scale_to_m)),
            rotation: Some(rotator_to_gltf_quat(actor.rotation)),
            scale: (scale != [1.0, 1.0, 1.0]).then_some(scale),
            extras: Some(serde_json::json!({ "class": actor.class })),
            ..Default::default()
        });
    }

    let sanitize = |v: f32, fallback: f32| if v.is_finite() { v } else { fallback };
    let mut punctual_lights = Vec::new();
    for light in lights {
        let kind_str = match light.kind {
            IrLightKind::Point => "point",
            IrLightKind::Spot => "spot",
            IrLightKind::Directional => "directional",
            IrLightKind::Sky => continue,
        };
        let light_idx = punctual_lights.len();
        // glTF caps light colour at 1: HDR brightness moves into intensity,
        // which keeps the hue.
        let rgb = light.color.map(|c| hdr_channel(c, 1.0));
        let peak = rgb[0].max(rgb[1]).max(rgb[2]).max(1.0);
        let color = rgb.map(|c| c / peak);
        let intensity = (hdr_channel(light.intensity, 1.0) * peak).min(f32::MAX);
        let radius = sanitize(light.radius, 0.0).max(0.0);
        let mut entry = serde_json::json!({
            "name": light.name,
            "type": kind_str,
            "color": color,
            "intensity": intensity,
        });
        let scaled_range = radius * scale_to_m;
        if matches!(light.kind, IrLightKind::Point | IrLightKind::Spot)
            && scaled_range.is_finite()
            && scaled_range > 0.0
        {
            entry["range"] = serde_json::json!(scaled_range);
        }
        if light.kind == IrLightKind::Spot {
            let outer = sanitize(light.outer_cone_deg, 44.0)
                .clamp(0.1, 89.9)
                .to_radians();
            let inner = sanitize(light.inner_cone_deg, 0.0)
                .clamp(0.0, 89.8)
                .to_radians()
                .min(outer * 0.999);
            entry["spot"] = serde_json::json!({
                "innerConeAngle": inner,
                "outerConeAngle": outer,
            });
        }
        punctual_lights.push(entry);

        let rotation = matches!(light.kind, IrLightKind::Spot | IrLightKind::Directional)
            .then(|| light_rotator_to_gltf_quat(light.rotation));
        let location = light.location.map(|c| sanitize(c, 0.0));
        children.push(doc.nodes.len() as u32);
        doc.nodes.push(GltfNode {
            name: Some(light.name.clone()),
            translation: Some(transform_position(location, scale_to_m).map(|c| sanitize(c, 0.0))),
            rotation,
            extras: Some(serde_json::json!({ "class": light.class })),
            extensions: Some(serde_json::json!({
                "KHR_lights_punctual": { "light": light_idx }
            })),
            ..Default::default()
        });
    }
    if !punctual_lights.is_empty() {
        if !doc
            .extensions_used
            .iter()
            .any(|e| e == "KHR_lights_punctual")
        {
            doc.extensions_used.push("KHR_lights_punctual".to_string());
        }
        let root_ext = doc.extensions.get_or_insert_with(|| serde_json::json!({}));
        if let Some(obj) = root_ext.as_object_mut() {
            obj.insert(
                "KHR_lights_punctual".to_string(),
                serde_json::json!({ "lights": punctual_lights }),
            );
        }
    }

    doc.nodes[0].children = (!children.is_empty()).then_some(children);
    doc.add_slot_materials(
        slot_materials,
        slot_textures,
        slot_normals,
        slot_emissive,
        &[],
        texture_dir,
    )?;
    Ok(doc.finish(stats))
}

fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

/// Orientation for glTF `KHR_lights_punctual` nodes: glTF lights shine along
/// `-Z`, whereas Unreal lights shine along `+X`. Composes `-90°` around `+Y`
/// (`-Z -> +X`) before applying the actor's glTF rotation.
fn light_rotator_to_gltf_quat(rotation: [i32; 3]) -> [f32; 4] {
    let q_minus_z_to_plus_x = [
        0.0,
        -std::f32::consts::FRAC_1_SQRT_2,
        0.0,
        std::f32::consts::FRAC_1_SQRT_2,
    ];
    quat_mul(rotator_to_gltf_quat(rotation), q_minus_z_to_plus_x)
}

/// An Unreal `FRotator` as a glTF-space quaternion `(x, y, z, w)`: the
/// Unreal rotation matrix conjugated by the Y/Z axis swap.
pub(crate) fn rotator_to_gltf_quat(rotation: [i32; 3]) -> [f32; 4] {
    let rows = crate::ir::math::rotator_axes(rotation[0], rotation[1], rotation[2]);
    // Unreal column-vector matrix: M[r][c] = rows[c][r]. Swap Y/Z on both
    // sides (S M S) to get the glTF-space matrix.
    let swap = |i: usize| [0, 2, 1][i];
    let m = |r: usize, c: usize| rows[swap(c)][swap(r)];
    let trace = m(0, 0) + m(1, 1) + m(2, 2);
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [
            (m(2, 1) - m(1, 2)) / s,
            (m(0, 2) - m(2, 0)) / s,
            (m(1, 0) - m(0, 1)) / s,
            0.25 * s,
        ]
    } else if m(0, 0) > m(1, 1) && m(0, 0) > m(2, 2) {
        let s = (1.0 + m(0, 0) - m(1, 1) - m(2, 2)).sqrt() * 2.0;
        [
            0.25 * s,
            (m(0, 1) + m(1, 0)) / s,
            (m(0, 2) + m(2, 0)) / s,
            (m(2, 1) - m(1, 2)) / s,
        ]
    } else if m(1, 1) > m(2, 2) {
        let s = (1.0 + m(1, 1) - m(0, 0) - m(2, 2)).sqrt() * 2.0;
        [
            (m(0, 1) + m(1, 0)) / s,
            0.25 * s,
            (m(1, 2) + m(2, 1)) / s,
            (m(0, 2) - m(2, 0)) / s,
        ]
    } else {
        let s = (1.0 + m(2, 2) - m(0, 0) - m(1, 1)).sqrt() * 2.0;
        [
            (m(0, 2) + m(2, 0)) / s,
            (m(1, 2) + m(2, 1)) / s,
            0.25 * s,
            (m(1, 0) - m(0, 1)) / s,
        ]
    };
    let len = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    q.map(|v| v / len)
}

// ---------------------------------------------------------------------------
// Coordinate conversion (UEViewer ExportGLTF.cpp)
// ---------------------------------------------------------------------------

/// A glTF factor in `[0, 1]`. A non-finite source value becomes `fallback`:
/// serde_json writes NaN and infinity as `null`, which glTF rejects.
fn unit_factor(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        fallback
    }
}

/// A finite, non-negative value that may exceed 1 (HDR colour or intensity).
fn hdr_channel(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.max(0.0)
    } else {
        fallback
    }
}

fn unlit_axis_samples(
    pixel: u32,
    source_size: u32,
    output_size: u32,
    nearest: bool,
) -> impl Iterator<Item = (usize, f64)> + Clone {
    let scale = f64::from(source_size) / f64::from(output_size);
    let center = (f64::from(pixel) + 0.5) * scale;
    let (start, end) = if source_size > output_size {
        // Average the full output pixel footprint in linear colour.
        (f64::from(pixel) * scale, f64::from(pixel + 1) * scale)
    } else if nearest {
        (center.floor(), center.floor() + 1.0)
    } else {
        (center - 0.5, center + 0.5)
    };
    (start.floor() as i64..end.ceil() as i64).map(move |texel| {
        let weight = (end.min((texel + 1) as f64) - start.max(texel as f64)) / (end - start);
        (texel.rem_euclid(i64::from(source_size)) as usize, weight)
    })
}

fn sample_unlit_rgb(
    mip: &IrTextureMip,
    [x, y]: [u32; 2],
    [width, height]: [u32; 2],
    nearest: bool,
    srgb: &[f64; 256],
) -> [f64; 3] {
    if [mip.width, mip.height] == [width, height] {
        let offset = (y as usize * width as usize + x as usize) * 4;
        return std::array::from_fn(|c| srgb[mip.pixels[offset + c] as usize]);
    }
    let columns = unlit_axis_samples(x, mip.width, width, nearest);
    let mut rgb = [0.0; 3];
    for (row, wy) in unlit_axis_samples(y, mip.height, height, nearest) {
        for (column, wx) in columns.clone() {
            let offset = (row * mip.width as usize + column) * 4;
            for (c, result) in rgb.iter_mut().enumerate() {
                *result += srgb[mip.pixels[offset + c] as usize] * wx * wy;
            }
        }
    }
    rgb
}

fn compose_unlit_png(
    base: Option<&IrTexture>,
    glow: &IrTexture,
    base_rgb: [f32; 3],
    glow_rgb: [f32; 3],
    nearest: bool,
) -> Result<(Vec<u8>, f32)> {
    fn base_mip(texture: &IrTexture) -> Result<&IrTextureMip> {
        let mip = texture
            .base()
            .filter(|m| m.width != 0 && m.height != 0)
            .ok_or_else(|| ParseError::InvalidData {
                offset: 0,
                message: format!("unlit texture {} has no usable base mip", texture.name),
            })?;
        if u64::from(mip.width) * u64::from(mip.height) > (usize::MAX / 4) as u64 {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: "texture dimensions overflow".into(),
            });
        }
        mip.validate()?;
        Ok(mip)
    }

    let base = base.map(base_mip).transpose()?;
    let glow = base_mip(glow)?;
    // Bound the generated mip to 64 MiB. Keep the original images untouched.
    let width = base
        .map_or(glow.width, |b| b.width.max(glow.width))
        .min(4096);
    let height = base
        .map_or(glow.height, |b| b.height.max(glow.height))
        .min(4096);
    let srgb = std::array::from_fn(|i| {
        let c = i as f64 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    let composed_rgb = |x, y| {
        let sample = |mip| sample_unlit_rgb(mip, [x, y], [width, height], nearest, &srgb);
        let base = base.map_or([1.0; 3], sample);
        let glow = sample(glow);
        std::array::from_fn::<_, 3, _>(|c| {
            base[c] * f64::from(base_rgb[c]) + glow[c] * f64::from(glow_rgb[c])
        })
    };
    let mut strength = 1.0_f64;
    if base_rgb
        .into_iter()
        .zip(glow_rgb)
        .any(|(base, glow)| f64::from(base) + f64::from(glow) > 1.0)
    {
        // Only a potentially HDR image needs a peak pass. Recompute the pixels
        // below to avoid holding a second full-size image during quantization.
        for y in 0..height {
            for x in 0..width {
                strength = composed_rgb(x, y).into_iter().fold(strength, f64::max);
            }
        }
    }
    let strength = strength.min(f64::from(f32::MAX)) as f32;
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            for c in composed_rgb(x, y) {
                let c = (c / f64::from(strength)).clamp(0.0, 1.0);
                let srgb = if c <= 0.0031308 {
                    12.92 * c
                } else {
                    1.055 * c.powf(1.0 / 2.4) - 0.055
                };
                pixels.push((srgb * 255.0).round() as u8);
            }
            pixels.push(255);
        }
    }
    let mut composed = IrTexture::new("Composed unlit emission");
    composed.push_mip(IrTextureMip::new(width, height, pixels)?)?;
    Ok((super::png::encode_texture_png(&composed)?, strength))
}

fn alpha_mode_for(blend_mode: BlendMode) -> &'static str {
    match blend_mode {
        BlendMode::Translucent => "BLEND",
        BlendMode::Masked => "MASK",
        BlendMode::Opaque | BlendMode::Additive | BlendMode::Modulate => "OPAQUE",
    }
}

fn transform_scale(s: [f32; 3]) -> [f32; 3] {
    [s[0], s[2], s[1]]
}

fn transform_position(p: [f32; 3], scale_to_m: f32) -> [f32; 3] {
    [p[0], p[2], p[1]].map(|v| v * scale_to_m)
}

pub(crate) fn transform_rotation(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[2], -q[1], q[3]]
}

// ---------------------------------------------------------------------------
// JSON model
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct GltfRoot {
    asset: GltfAsset,
    scene: u32,
    scenes: Vec<GltfScene>,
    nodes: Vec<GltfNode>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    skins: Vec<GltfSkin>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    meshes: Vec<GltfMesh>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    materials: Vec<GltfMaterial>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    textures: Vec<GltfTexture>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    images: Vec<GltfImage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    samplers: Vec<GltfSampler>,
    // glTF forbids empty arrays: a map with no geometry (a code package such
    // as SniperTracer.u) has no buffer, views or accessors at all.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    buffers: Vec<GltfBuffer>,
    #[serde(rename = "bufferViews", skip_serializing_if = "Vec::is_empty")]
    buffer_views: Vec<GltfBufferView>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    accessors: Vec<GltfAccessor>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    animations: Vec<GltfAnimation>,
    #[serde(rename = "extensionsUsed", skip_serializing_if = "Vec::is_empty")]
    extensions_used: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extensions: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct GltfAsset {
    version: &'static str,
    generator: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    extras: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct GltfScene {
    nodes: Vec<u32>,
}

#[derive(Serialize, Default)]
struct GltfNode {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mesh: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skin: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    children: Option<Vec<u32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    translation: Option<[f32; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rotation: Option<[f32; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scale: Option<[f32; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extras: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extensions: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct GltfSkin {
    #[serde(
        rename = "inverseBindMatrices",
        skip_serializing_if = "Option::is_none"
    )]
    inverse_bind_matrices: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skeleton: Option<u32>,
    joints: Vec<u32>,
}

#[derive(Serialize)]
struct GltfMesh {
    name: String,
    primitives: Vec<GltfPrimitive>,
}

#[derive(Serialize)]
struct GltfPrimitive {
    attributes: BTreeMap<String, u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    indices: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    material: Option<u32>,
    mode: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    targets: Vec<BTreeMap<String, u32>>,
    /// The section's material slot index, kept around so `export_closure` can
    /// fill in `material` once the slot materials are known. Not serialized.
    #[serde(skip)]
    material_slot: i32,
}

#[derive(Serialize)]
struct GltfMaterial {
    name: String,
    #[serde(rename = "pbrMetallicRoughness")]
    pbr_metallic_roughness: GltfPbrMetallicRoughness,
    #[serde(rename = "normalTexture", skip_serializing_if = "Option::is_none")]
    normal_texture: Option<GltfTextureRef>,
    #[serde(rename = "emissiveTexture", skip_serializing_if = "Option::is_none")]
    emissive_texture: Option<GltfTextureRef>,
    #[serde(rename = "emissiveFactor", skip_serializing_if = "Option::is_none")]
    emissive_factor: Option<[f32; 3]>,
    #[serde(rename = "alphaMode")]
    alpha_mode: &'static str,
    #[serde(rename = "alphaCutoff", skip_serializing_if = "Option::is_none")]
    alpha_cutoff: Option<f32>,
    #[serde(rename = "doubleSided")]
    double_sided: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    extensions: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extras: Option<GltfMaterialExtras>,
}

/// Original slot settings of an Unrealizer unlit glTF material whose RGB is
/// represented as emission for external viewers.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GltfMaterialExtras {
    pub unrealizer_unlit: GltfUnlitSource,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GltfUnlitSource {
    pub base_rgb: [f32; 3],
    pub glow_rgb: [f32; 3],
    pub glow_texture: Option<u32>,
    pub exported_emission: GltfUnlitEmission,
    pub metallic_factor: f32,
    pub metal_rough_texture: Option<u32>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GltfUnlitEmission {
    pub texture: u32,
    pub factor: [f32; 3],
    pub strength: f32,
}

#[derive(Serialize)]
struct GltfPbrMetallicRoughness {
    #[serde(rename = "baseColorFactor")]
    base_color_factor: [f32; 4],
    #[serde(rename = "baseColorTexture", skip_serializing_if = "Option::is_none")]
    base_color_texture: Option<GltfTextureRef>,
    #[serde(rename = "roughnessFactor")]
    roughness_factor: f32,
    #[serde(rename = "metallicFactor")]
    metallic_factor: f32,
    #[serde(
        rename = "metallicRoughnessTexture",
        skip_serializing_if = "Option::is_none"
    )]
    metallic_roughness_texture: Option<GltfTextureRef>,
}

#[derive(Serialize)]
struct GltfTextureRef {
    index: u32,
}

#[derive(Serialize)]
struct GltfTexture {
    sampler: u32,
    source: u32,
}

#[derive(Serialize)]
struct GltfImage {
    #[serde(skip_serializing_if = "Option::is_none")]
    uri: Option<String>,
    #[serde(rename = "bufferView", skip_serializing_if = "Option::is_none")]
    buffer_view: Option<u32>,
    #[serde(rename = "mimeType", skip_serializing_if = "Option::is_none")]
    mime_type: Option<&'static str>,
}

#[derive(Serialize)]
struct GltfSampler {
    #[serde(rename = "magFilter")]
    mag_filter: u32,
    #[serde(rename = "minFilter")]
    min_filter: u32,
    #[serde(rename = "wrapS")]
    wrap_s: u32,
    #[serde(rename = "wrapT")]
    wrap_t: u32,
}

#[derive(Serialize)]
struct GltfBuffer {
    #[serde(rename = "byteLength")]
    byte_length: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    uri: Option<String>,
}

#[derive(Serialize)]
struct GltfBufferView {
    buffer: u32,
    #[serde(rename = "byteOffset")]
    byte_offset: u32,
    #[serde(rename = "byteLength")]
    byte_length: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<u32>,
}

#[derive(Serialize)]
struct GltfAccessor {
    #[serde(rename = "bufferView", skip_serializing_if = "Option::is_none")]
    buffer_view: Option<u32>,
    #[serde(rename = "byteOffset", skip_serializing_if = "Option::is_none")]
    byte_offset: Option<u32>,
    #[serde(rename = "componentType")]
    component_type: u32,
    count: u32,
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    min: Option<Vec<f32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max: Option<Vec<f32>>,
}

#[derive(Serialize)]
struct GltfAnimation {
    name: String,
    samplers: Vec<GltfAnimationSampler>,
    channels: Vec<GltfAnimationChannel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extras: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct GltfAnimationSampler {
    input: u32,
    output: u32,
    interpolation: &'static str,
}

#[derive(Serialize)]
struct GltfAnimationChannel {
    sampler: u32,
    target: GltfAnimationTarget,
}

#[derive(Serialize)]
struct GltfAnimationTarget {
    node: u32,
    path: &'static str,
}

// ---------------------------------------------------------------------------
// Builder
// ---------------------------------------------------------------------------

struct Document {
    scale_to_m: f32,
    asset: GltfAsset,
    bin: Vec<u8>,
    buffer_views: Vec<GltfBufferView>,
    accessors: Vec<GltfAccessor>,
    meshes: Vec<GltfMesh>,
    materials: Vec<GltfMaterial>,
    textures: Vec<GltfTexture>,
    images: Vec<GltfImage>,
    samplers: Vec<GltfSampler>,
    nodes: Vec<GltfNode>,
    skins: Vec<GltfSkin>,
    animations: Vec<GltfAnimation>,
    bin_uri: String,
    extensions_used: Vec<String>,
    extensions: Option<serde_json::Value>,
}

impl Document {
    fn for_mesh(bin_uri: &str, mesh: &IrSkeletalMesh, mode: ExportScaleMode) -> Self {
        let scale_to_m = gltf_scale_to_m(mesh.meters_per_uu, mesh.legacy_placement.as_ref(), mode);
        Self::new(bin_uri, mesh.meters_per_uu, mode, scale_to_m)
    }

    fn new(bin_uri: &str, meters_per_uu: f32, mode: ExportScaleMode, scale_to_m: f32) -> Self {
        let (units, label) = match mode {
            ExportScaleMode::Physical => (meters_per_uu, "physical"),
            ExportScaleMode::RawUu => (METERS_PER_UU_UE45, "raw"),
        };
        Document {
            scale_to_m,
            asset: GltfAsset {
                version: "2.0",
                generator: "unrealizer",
                extras: Some(serde_json::json!({
                    "unrealizer_meters_per_uu": units,
                    "unrealizer_scale_mode": label,
                })),
            },
            bin: Vec::new(),
            buffer_views: Vec::new(),
            accessors: Vec::new(),
            meshes: Vec::new(),
            materials: Vec::new(),
            textures: Vec::new(),
            images: Vec::new(),
            samplers: Vec::new(),
            nodes: Vec::new(),
            skins: Vec::new(),
            animations: Vec::new(),
            bin_uri: buffer_uri(bin_uri),
            extensions_used: Vec::new(),
            extensions: None,
        }
    }

    fn align4(&mut self) {
        while !self.bin.len().is_multiple_of(4) {
            self.bin.push(0);
        }
    }

    fn add_png_texture(&mut self, png: &[u8], sampler: u32) -> Result<GltfTextureRef> {
        self.align4();
        if self.bin.len().saturating_add(png.len()) > u32::MAX as usize {
            return Err(ParseError::Unsupported("glTF buffer exceeds 4 GiB".into()));
        }
        let view = self.buffer_views.len() as u32;
        self.buffer_views.push(GltfBufferView {
            buffer: 0,
            byte_offset: self.bin.len() as u32,
            byte_length: png.len() as u32,
            target: None,
        });
        self.bin.extend_from_slice(png);
        let source = self.images.len() as u32;
        self.images.push(GltfImage {
            uri: None,
            buffer_view: Some(view),
            mime_type: Some("image/png"),
        });
        let index = self.textures.len() as u32;
        self.textures.push(GltfTexture { sampler, source });
        Ok(GltfTextureRef { index })
    }

    /// Allocate a buffer view and accessor header and reserve `byte_len` bytes
    /// directly inside `self.bin`, avoiding intermediate per-accessor `Vec<u8>`.
    fn begin_accessor(
        &mut self,
        byte_len: usize,
        component_type: u32,
        count: usize,
        kind: &'static str,
        target: Option<u32>,
    ) -> u32 {
        self.align4();
        let byte_offset = self.bin.len() as u32;
        self.bin.reserve(byte_len);
        let view = self.buffer_views.len() as u32;
        self.buffer_views.push(GltfBufferView {
            buffer: 0,
            byte_offset,
            byte_length: byte_len as u32,
            target,
        });
        let accessor = self.accessors.len() as u32;
        self.accessors.push(GltfAccessor {
            buffer_view: Some(view),
            byte_offset: None,
            component_type,
            count: count as u32,
            kind,
            min: None,
            max: None,
        });
        accessor
    }

    fn add_f32_vec_accessor(&mut self, data: &[f32], components: usize, kind: &'static str) -> u32 {
        let accessor = self.begin_accessor(
            data.len() * 4,
            FLOAT,
            data.len() / components,
            kind,
            Some(ARRAY_BUFFER),
        );
        for v in data {
            self.bin.extend_from_slice(&v.to_le_bytes());
        }
        accessor
    }

    /// Animation sampler output: same layout as a vertex attribute, but its
    /// buffer view must not carry the ARRAY_BUFFER target.
    fn add_f32_anim_output(&mut self, data: &[f32], components: usize, kind: &'static str) -> u32 {
        let accessor =
            self.begin_accessor(data.len() * 4, FLOAT, data.len() / components, kind, None);
        for v in data {
            self.bin.extend_from_slice(&v.to_le_bytes());
        }
        accessor
    }

    fn add_u16_vec_accessor(&mut self, data: &[u16], components: usize, kind: &'static str) -> u32 {
        let accessor = self.begin_accessor(
            data.len() * 2,
            UNSIGNED_SHORT,
            data.len() / components,
            kind,
            Some(ARRAY_BUFFER),
        );
        for v in data {
            self.bin.extend_from_slice(&v.to_le_bytes());
        }
        accessor
    }

    fn add_u32_scalar_accessor(&mut self, data: &[u32]) -> u32 {
        let accessor = self.begin_accessor(
            data.len() * 4,
            UNSIGNED_INT,
            data.len(),
            "SCALAR",
            Some(ELEMENT_ARRAY_BUFFER),
        );
        for v in data {
            self.bin.extend_from_slice(&v.to_le_bytes());
        }
        accessor
    }

    fn add_f32_scalar_accessor(&mut self, data: &[f32]) -> u32 {
        let accessor = self.begin_accessor(data.len() * 4, FLOAT, data.len(), "SCALAR", None);
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for &v in data {
            lo = lo.min(v);
            hi = hi.max(v);
            self.bin.extend_from_slice(&v.to_le_bytes());
        }
        // glTF requires min/max on animation sampler inputs (every scalar
        // float accessor here is one, or a weights output).
        if !data.is_empty() {
            if let Some(acc) = self.accessors.get_mut(accessor as usize) {
                acc.min = Some(vec![lo]);
                acc.max = Some(vec![hi]);
            }
        }
        accessor
    }

    fn add_f32_matrix_accessor(&mut self, data: &[f32], count: usize, kind: &'static str) -> u32 {
        let accessor = self.begin_accessor(data.len() * 4, FLOAT, count, kind, None);
        for v in data {
            self.bin.extend_from_slice(&v.to_le_bytes());
        }
        accessor
    }

    fn add_mesh(&mut self, mesh: &IrSkeletalMesh, stats: &mut GltfStats) -> Result<u32> {
        // Standalone meshes may carry joint attributes without a skeleton.
        let joint_count = if mesh.vertices.iter().all(|v| v.influences.is_empty()) {
            0
        } else if mesh.skeleton.bones.is_empty() {
            usize::from(u16::MAX) + 1
        } else {
            mesh.skeleton.bone_count()
        };
        self.add_mesh_with_skin(mesh, joint_count, stats)
    }

    fn add_mesh_with_skin(
        &mut self,
        mesh: &IrSkeletalMesh,
        joint_count: usize,
        stats: &mut GltfStats,
    ) -> Result<u32> {
        let skinned = joint_count != 0;
        // Vertex attributes (shared across all primitives).
        let mut positions = Vec::with_capacity(mesh.vertices.len() * 3);
        let mut normals = Vec::with_capacity(mesh.vertices.len() * 3);
        let mut uvs = Vec::with_capacity(mesh.vertices.len() * 2);
        let mut joints = Vec::with_capacity(mesh.vertices.len() * 4);
        let mut weights = Vec::with_capacity(mesh.vertices.len() * 4);

        let mut pos_min = [f32::INFINITY; 3];
        let mut pos_max = [f32::NEG_INFINITY; 3];

        let fallback_normals = crate::ir::mesh::has_placeholder_normals(mesh)
            .then(|| crate::ir::mesh::smooth_vertex_normals(mesh));

        for (vi, v) in mesh.vertices.iter().enumerate() {
            let p = transform_position(v.position, self.scale_to_m);
            for k in 0..3 {
                positions.push(p[k]);
                pos_min[k] = pos_min[k].min(p[k]);
                pos_max[k] = pos_max[k].max(p[k]);
            }
            let raw_n = fallback_normals.as_ref().map_or(v.normal, |calc| calc[vi]);
            let n = [raw_n[0], raw_n[2], raw_n[1]];
            normals.extend_from_slice(&unit_normal(n));
            // Some shipped meshes carry NaN UVs; glTF forbids non-finite floats.
            uvs.extend(v.uv.map(|c| if c.is_finite() { c } else { 0.0 }));
            if !skinned {
                continue;
            }
            // glTF JOINTS_0/WEIGHTS_0 are VEC4: merge duplicate bones, keep
            // the 4 heaviest influences and renormalize them to sum to 1.
            let mut merged: Vec<(u32, f32)> = Vec::with_capacity(v.influences.len());
            let invalid = |reason: &str| crate::error::ParseError::InvalidData {
                offset: 0,
                message: format!("mesh {} vertex {vi} has {reason}", mesh.name),
            };
            for inf in &v.influences {
                if inf.weight == 0.0 {
                    continue;
                }
                if !inf.weight.is_finite() || inf.weight < 0.0 {
                    return Err(invalid("an invalid joint weight"));
                }
                if inf.bone as usize >= joint_count || inf.bone > u32::from(u16::MAX) {
                    return Err(invalid(&format!("an out-of-range joint {}", inf.bone)));
                }
                match merged.iter_mut().find(|(b, _)| *b == inf.bone) {
                    Some(entry) => entry.1 += inf.weight,
                    None => merged.push((inf.bone, inf.weight)),
                }
            }
            merged.sort_by(|a, b| b.1.total_cmp(&a.1));
            let total: f32 = merged.iter().take(4).map(|(_, w)| *w).sum();
            if !total.is_finite() {
                return Err(invalid("a non-finite joint weight sum"));
            }
            if merged.len() > 4 {
                let dropped: f64 = merged[4..].iter().map(|(_, w)| f64::from(*w)).sum();
                let sum: f64 = merged.iter().map(|(_, w)| f64::from(*w)).sum();
                stats.reduced_vertices += 1;
                stats.max_dropped_weight = stats.max_dropped_weight.max(dropped / sum);
            }
            for k in 0..4 {
                match merged.get(k) {
                    Some(&(bone, weight)) if total > 0.0 => {
                        joints.push(bone as u16);
                        weights.push(weight / total);
                    }
                    _ => {
                        joints.push(0);
                        weights.push(if k == 0 { 1.0 } else { 0.0 });
                    }
                }
            }
        }

        let position_accessor = self.add_f32_vec_accessor(&positions, 3, "VEC3");
        let normal_accessor = self.add_f32_vec_accessor(&normals, 3, "VEC3");
        let uv_accessor = self.add_f32_vec_accessor(&uvs, 2, "VEC2");
        let (joints_accessor, weights_accessor) = if skinned {
            (
                Some(self.add_u16_vec_accessor(&joints, 4, "VEC4")),
                Some(self.add_f32_vec_accessor(&weights, 4, "VEC4")),
            )
        } else {
            (None, None)
        };
        if let Some(acc) = self.accessors.get_mut(position_accessor as usize) {
            acc.min = Some(pos_min.to_vec());
            acc.max = Some(pos_max.to_vec());
        }

        // Morph targets (vertex animation). Each target's POSITION accessor
        // holds per-vertex deltas, transformed the same way as base positions.
        let mut targets = Vec::with_capacity(mesh.morph_targets.len());
        for morph in &mesh.morph_targets {
            let mut deltas = Vec::with_capacity(morph.position_deltas.len() * 3);
            for d in &morph.position_deltas {
                let t = transform_position(*d, self.scale_to_m);
                deltas.extend_from_slice(&t);
            }
            let delta_accessor = self.add_f32_vec_accessor(&deltas, 3, "VEC3");
            // glTF requires bounds on every POSITION accessor, targets included.
            let (mut lo, mut hi) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
            for d in deltas.as_chunks::<3>().0 {
                for k in 0..3 {
                    lo[k] = lo[k].min(d[k]);
                    hi[k] = hi[k].max(d[k]);
                }
            }
            if let Some(acc) = self.accessors.get_mut(delta_accessor as usize) {
                acc.min = Some(lo.to_vec());
                acc.max = Some(hi.to_vec());
            }
            let mut target = BTreeMap::new();
            target.insert("POSITION".to_string(), delta_accessor);
            targets.push(target);
        }

        // One primitive per section, each with its own index accessor.
        let mut primitives = Vec::new();
        for (material_slot, index_slice) in super::section_indices(mesh) {
            let index_accessor = self.add_u32_scalar_accessor(index_slice);
            let mut attributes = BTreeMap::new();
            attributes.insert("POSITION".to_string(), position_accessor);
            attributes.insert("NORMAL".to_string(), normal_accessor);
            attributes.insert("TEXCOORD_0".to_string(), uv_accessor);
            if let (Some(j), Some(w)) = (joints_accessor, weights_accessor) {
                attributes.insert("JOINTS_0".to_string(), j);
                attributes.insert("WEIGHTS_0".to_string(), w);
            }
            primitives.push(GltfPrimitive {
                attributes,
                indices: Some(index_accessor),
                material: None,
                mode: 4,
                targets: targets.clone(),
                material_slot,
            });
        }
        if primitives.is_empty() {
            // No usable indices. Keep the vertices.
            let mut attributes = BTreeMap::new();
            attributes.insert("POSITION".to_string(), position_accessor);
            primitives.push(GltfPrimitive {
                attributes,
                indices: None,
                material: None,
                mode: 4,
                targets,
                material_slot: -1,
            });
        }

        let index = self.meshes.len() as u32;
        self.meshes.push(GltfMesh {
            name: mesh.name.clone(),
            primitives,
        });
        Ok(index)
    }

    fn add_animation(
        &mut self,
        seq: &crate::ir::IrAnimSequence,
        skeleton: &IrSkeleton,
        morph_targets: &[crate::ir::IrMorphTarget],
    ) -> Result<()> {
        let mut samplers = Vec::new();
        let mut channels = Vec::new();
        // glTF allows one channel per node and path. A second track for the
        // same bone (duplicate bone names in the source) is dropped.
        let mut seen = vec![false; skeleton.bone_count()];

        for track in &seq.tracks {
            if track.bone >= skeleton.bone_count() || track.times.is_empty() {
                continue;
            }
            if std::mem::replace(&mut seen[track.bone], true) {
                continue;
            }
            let track = &*rising_keys(track);
            if track.times.is_empty() {
                continue;
            }
            let node = track.bone as u32 + 1;
            let mut times_accessor = None;

            if !track.rotations.is_empty() {
                let transformed: Vec<_> = track
                    .rotations
                    .iter()
                    .map(|q| transform_rotation(*q))
                    .collect();
                let (rot_times, rotations) =
                    oversample_rotation_track(&track.times, &transformed, MAX_ROTATION_STEP_RAD);
                let rot_times_accessor = self.add_f32_scalar_accessor(&rot_times);
                // A truncated track can regain its original length through subdivision.
                if rot_times == track.times {
                    times_accessor = Some(rot_times_accessor);
                }
                let output = self.add_f32_anim_output(rotations.as_flattened(), 4, "VEC4");
                let sampler = samplers.len() as u32;
                samplers.push(GltfAnimationSampler {
                    input: rot_times_accessor,
                    output,
                    interpolation: "LINEAR",
                });
                channels.push(GltfAnimationChannel {
                    sampler,
                    target: GltfAnimationTarget {
                        node,
                        path: "rotation",
                    },
                });
            }

            if !track.translations.is_empty() {
                let count = track.translations.len().min(track.times.len());
                let input = if count == track.times.len() {
                    *times_accessor
                        .get_or_insert_with(|| self.add_f32_scalar_accessor(&track.times))
                } else {
                    self.add_f32_scalar_accessor(&track.times[..count])
                };
                let mut translations = Vec::with_capacity(count * 3);
                for p in &track.translations[..count] {
                    translations.extend_from_slice(&transform_position(*p, self.scale_to_m));
                }
                let output = self.add_f32_anim_output(&translations, 3, "VEC3");
                let sampler = samplers.len() as u32;
                samplers.push(GltfAnimationSampler {
                    input,
                    output,
                    interpolation: "LINEAR",
                });
                channels.push(GltfAnimationChannel {
                    sampler,
                    target: GltfAnimationTarget {
                        node,
                        path: "translation",
                    },
                });
            }

            let bind_scale_non_identity = !is_identity_scale(skeleton.bones[track.bone].bind_scale);
            if !track.scales.is_empty()
                && (bind_scale_non_identity || track.scales.iter().any(|&s| !is_identity_scale(s)))
            {
                let count = track.scales.len().min(track.times.len());
                let input = if count == track.times.len() {
                    *times_accessor
                        .get_or_insert_with(|| self.add_f32_scalar_accessor(&track.times))
                } else {
                    self.add_f32_scalar_accessor(&track.times[..count])
                };
                let scales: Vec<f32> = track.scales[..count]
                    .iter()
                    .flat_map(|&s| transform_scale(s))
                    .collect();
                let output = self.add_f32_anim_output(&scales, 3, "VEC3");
                let sampler = samplers.len() as u32;
                samplers.push(GltfAnimationSampler {
                    input,
                    output,
                    interpolation: "LINEAR",
                });
                channels.push(GltfAnimationChannel {
                    sampler,
                    target: GltfAnimationTarget {
                        node,
                        path: "scale",
                    },
                });
            }
        }

        let mut morphs = Vec::new();
        let mut times = Vec::new();
        let mut auxiliary = Vec::new();
        for curve in &seq.curves {
            let (curve_times, values) = resample_float_curve(curve, seq.rate);
            if let Some(index) = morph_targets
                .iter()
                .position(|target| target.name.eq_ignore_ascii_case(&curve.name))
            {
                times.extend(curve_times);
                morphs.push((index, curve));
            } else {
                auxiliary.push(serde_json::json!({
                    "name": curve.name,
                    "flags": curve.flags,
                    "times": curve_times,
                    "values": values,
                }));
            }
        }

        // glTF packs every target into one row per time, in mesh target order.
        if !times.is_empty() {
            // All targets share one interpolation mode. Preserve holds when
            // every animated segment is constant; otherwise insert a pre-step
            // hold sample before each Constant jump so LINEAR doesn't ramp it.
            let stepped = morphs.iter().all(|(_, curve)| {
                curve
                    .keys
                    .windows(2)
                    .all(|pair| pair[0].interp == crate::ir::IrCurveInterp::Constant)
            });
            if !stepped {
                for &(_, curve) in &morphs {
                    for pair in curve.keys.windows(2) {
                        if pair[0].interp == crate::ir::IrCurveInterp::Constant
                            && pair[0].time.is_finite()
                            && pair[1].time.is_finite()
                            && pair[1].time - pair[0].time > 1e-4
                        {
                            let hold_t =
                                (pair[1].time - 1e-4).max(0.5 * (pair[0].time + pair[1].time));
                            if hold_t > pair[0].time && hold_t < pair[1].time {
                                times.push(hold_t);
                            }
                        }
                    }
                }
            }
            times.retain(|t| t.is_finite());
            times.sort_unstable_by(f32::total_cmp);
            times.dedup();
            let mut weights = vec![0.0; times.len() * morph_targets.len()];
            for (&time, row) in times
                .iter()
                .zip(weights.chunks_exact_mut(morph_targets.len()))
            {
                for &(index, curve) in &morphs {
                    row[index] = sample_float_curve(curve, time);
                }
            }
            let sampler = samplers.len() as u32;
            samplers.push(GltfAnimationSampler {
                input: self.add_f32_scalar_accessor(&times),
                output: self.add_f32_scalar_accessor(&weights),
                interpolation: if stepped { "STEP" } else { "LINEAR" },
            });
            channels.push(GltfAnimationChannel {
                sampler,
                target: GltfAnimationTarget {
                    node: 0,
                    path: "weights",
                },
            });
        }

        // glTF 2.0 requires animations to have at least one channel and sampler.
        if channels.is_empty() {
            return Ok(());
        }

        self.animations.push(GltfAnimation {
            name: seq.name.clone(),
            samplers,
            channels,
            extras: (!auxiliary.is_empty())
                .then(|| serde_json::json!({ "unrealizer_curves": auxiliary })),
        });
        Ok(())
    }

    /// Vertex animation: one `weights` channel on the mesh node (node 0).
    /// Mesh frame `f > 0` is morph target `f - 1` at weight 1 (frame 0 is the
    /// base pose, all weights 0); LINEAR interpolation between one-hot keys
    /// blends neighbouring frames the way the engine does.
    fn add_morph_animation(
        &mut self,
        seq: &crate::ir::IrMorphSequence,
        target_count: usize,
        skeletal_count: usize,
    ) {
        if target_count == 0 || seq.num_frames == 0 {
            return;
        }
        let rate = if seq.rate > 0.0 { seq.rate } else { 30.0 };
        let times: Vec<f32> = (0..seq.num_frames).map(|k| k as f32 / rate).collect();
        let mut weights = vec![0.0f32; seq.num_frames as usize * target_count];
        for k in 0..seq.num_frames as usize {
            let frame = seq.start_frame as usize + k;
            if frame > 0 && frame <= target_count {
                weights[k * target_count + frame - 1] = 1.0;
            }
        }
        let input = self.add_f32_scalar_accessor(&times);
        let output = self.add_f32_scalar_accessor(&weights);
        // Lossless bakes pair each bone clip with a same-named correction.
        let index = self.animations[..skeletal_count]
            .iter()
            .position(|anim| {
                anim.name == seq.name && !anim.channels.iter().any(|c| c.target.path == "weights")
            })
            .unwrap_or_else(|| {
                self.animations.push(GltfAnimation {
                    name: seq.name.clone(),
                    extras: None,
                    samplers: Vec::new(),
                    channels: Vec::new(),
                });
                self.animations.len() - 1
            });
        let animation = &mut self.animations[index];
        let sampler = animation.samplers.len() as u32;
        animation.samplers.push(GltfAnimationSampler {
            input,
            output,
            interpolation: "LINEAR",
        });
        animation.channels.push(GltfAnimationChannel {
            sampler,
            target: GltfAnimationTarget {
                node: 0,
                path: "weights",
            },
        });
    }

    /// Build one glTF material per slot and wire up images/textures/sampler
    /// for resolved slot textures, then set each primitive's `material` from
    /// its section's slot index.
    fn add_slot_materials(
        &mut self,
        slot_materials: &[Option<IrMaterial>],
        slot_textures: &[Option<IrTexture>],
        slot_normals: &[Option<IrTexture>],
        slot_emissive: &[Option<IrTexture>],
        slot_metal_rough: &[Option<IrTexture>],
        texture_dir: &str,
    ) -> Result<()> {
        let images = TextureFileAllocator::new().slot_images(
            slot_materials.len(),
            slot_textures,
            slot_normals,
            slot_emissive,
            slot_metal_rough,
        );
        let first_texture = self.textures.len() as u32;
        if !images.files.is_empty() {
            let sampler = self.samplers.len() as u32;
            self.samplers.push(GltfSampler {
                mag_filter: LINEAR,
                min_filter: LINEAR_MIPMAP_LINEAR,
                wrap_s: REPEAT,
                wrap_t: REPEAT,
            });
            for (file_name, _) in images.files {
                let source = self.images.len() as u32;
                self.images.push(GltfImage {
                    uri: Some(format!("{texture_dir}/{file_name}")),
                    buffer_view: None,
                    mime_type: None,
                });
                self.textures.push(GltfTexture { sampler, source });
            }
        }
        let mut nearest_sampler: Option<u32> = None;
        let mut nearest_textures: HashMap<u32, u32> = HashMap::new();
        let mut composed_textures = HashMap::new();
        for (i, material) in slot_materials.iter().enumerate() {
            let name = material
                .as_ref()
                .map(|m| m.name.clone())
                .unwrap_or_else(|| format!("Slot{i}"));
            let (
                mut base_color_factor,
                roughness_factor,
                mut metallic_factor,
                alpha_mode,
                alpha_cutoff,
                double_sided,
                emissive_color,
                unlit,
                no_smooth,
                has_emissive_map,
            ) = match material {
                Some(m) => {
                    let am = alpha_mode_for(m.blend_mode);
                    (
                        m.base_color_tint.map(|c| unit_factor(c, 1.0)),
                        unit_factor(m.roughness, 0.8),
                        unit_factor(m.metallic, 0.0),
                        am,
                        (am == "MASK").then(|| hdr_channel(m.alpha_cutoff, 0.5)),
                        m.two_sided,
                        [
                            hdr_channel(m.emissive_color[0], 0.0),
                            hdr_channel(m.emissive_color[1], 0.0),
                            hdr_channel(m.emissive_color[2], 0.0),
                        ],
                        m.unlit,
                        m.no_smooth,
                        m.emissive_map.is_some(),
                    )
                }
                None => (
                    [1.0, 1.0, 1.0, 1.0],
                    0.8,
                    0.0,
                    "OPAQUE",
                    None,
                    false,
                    [0.0, 0.0, 0.0],
                    false,
                    false,
                    false,
                ),
            };

            let [mut base_color_texture, mut normal_texture, mut glow_texture, mut metallic_roughness_texture] =
                images.indices[i].map(|idx| {
                    idx.map(|j| GltfTextureRef {
                        index: first_texture + j,
                    })
                });
            if no_smooth {
                let mut use_nearest = |slot_tex: &mut Option<GltfTextureRef>| {
                    if let Some(tex_ref) = slot_tex.as_mut() {
                        let source = self.textures[tex_ref.index as usize].source;
                        let sampler = *nearest_sampler.get_or_insert_with(|| {
                            let s = self.samplers.len() as u32;
                            self.samplers.push(GltfSampler {
                                mag_filter: NEAREST,
                                min_filter: LINEAR_MIPMAP_LINEAR,
                                wrap_s: REPEAT,
                                wrap_t: REPEAT,
                            });
                            s
                        });
                        let nearest_idx = *nearest_textures.entry(source).or_insert_with(|| {
                            let idx = self.textures.len() as u32;
                            self.textures.push(GltfTexture { sampler, source });
                            idx
                        });
                        tex_ref.index = nearest_idx;
                    }
                };
                use_nearest(&mut base_color_texture);
                use_nearest(&mut glow_texture);
                use_nearest(&mut normal_texture);
                use_nearest(&mut metallic_roughness_texture);
            }
            // A separate glow map takes precedence over the unlit fallback.
            let has_tint = emissive_color != [0.0; 3];
            let base_rgb = material.as_ref().map_or([1.0; 3], |m| {
                let [r, g, b, _] = m.base_color_tint;
                [r, g, b].map(|c| hdr_channel(c, 1.0))
            });
            let mut unlit_source = None;
            let (emissive_texture, emissive_factor) = if let Some(tex) = glow_texture {
                let glow_rgb = if has_tint { emissive_color } else { [1.0; 3] };
                if unlit
                    && material
                        .as_ref()
                        .is_some_and(|m| m.blend_mode != BlendMode::Modulate)
                {
                    let key = (
                        base_color_texture.as_ref().map(|base| base.index),
                        tex.index,
                        base_rgb.map(f32::to_bits),
                        glow_rgb.map(f32::to_bits),
                    );
                    let (index, strength) = if let Some(&existing) = composed_textures.get(&key) {
                        existing
                    } else {
                        let (png, strength) = compose_unlit_png(
                            slot_textures.get(i).and_then(Option::as_ref),
                            slot_emissive
                                .get(i)
                                .and_then(Option::as_ref)
                                .ok_or_else(|| ParseError::InvalidData {
                                    offset: 0,
                                    message: format!("missing glow texture for glTF slot {i}"),
                                })?,
                            base_rgb,
                            glow_rgb,
                            no_smooth,
                        )?;
                        let index = self
                            .add_png_texture(&png, self.textures[tex.index as usize].sampler)?
                            .index;
                        composed_textures.insert(key, (index, strength));
                        (index, strength)
                    };
                    unlit_source = Some((base_rgb, glow_rgb, Some(tex.index)));
                    (Some(GltfTextureRef { index }), Some([strength; 3]))
                } else {
                    (Some(tex), Some(glow_rgb))
                }
            } else if let Some(base) = base_color_texture.as_ref().filter(|_| unlit) {
                // A missing mask's multiplier must not spill onto the whole
                // surface. A failed decode may already have cleared both.
                let factor = if !has_emissive_map && has_tint {
                    emissive_color
                } else {
                    base_rgb
                };
                unlit_source = Some((factor, [0.0; 3], None));
                (Some(GltfTextureRef { index: base.index }), Some(factor))
            } else if has_tint && !has_emissive_map {
                (None, Some(emissive_color))
            } else {
                (None, None)
            };

            // glTF caps emissiveFactor at 1: brighter (HDR) glow colours,
            // as UT3 uses, go in KHR_materials_emissive_strength.
            let strength = emissive_factor.map_or(1.0, |f| f[0].max(f[1]).max(f[2]).max(1.0));
            let extensions = (strength > 1.0).then(|| {
                serde_json::json!({
                    "KHR_materials_emissive_strength": { "emissiveStrength": strength }
                })
            });
            let emissive_factor = emissive_factor.map(|f| f.map(|c| c / strength));
            let extras = unlit_source
                .zip(emissive_texture.as_ref())
                .zip(emissive_factor)
                .map(|(((base_rgb, glow_rgb, glow_texture), emitted), factor)| {
                    let extras = GltfMaterialExtras {
                        unrealizer_unlit: GltfUnlitSource {
                            base_rgb,
                            glow_rgb,
                            glow_texture,
                            metallic_factor,
                            metal_rough_texture: metallic_roughness_texture.take().map(|t| t.index),
                            exported_emission: GltfUnlitEmission {
                                texture: emitted.index,
                                factor,
                                strength,
                            },
                        },
                    };
                    // Retain base alpha while the visible colour comes from emission.
                    base_color_factor[..3].fill(0.0);
                    metallic_factor = 1.0;
                    extras
                });
            if extensions.is_some()
                && !self
                    .extensions_used
                    .iter()
                    .any(|e| e == "KHR_materials_emissive_strength")
            {
                self.extensions_used
                    .push("KHR_materials_emissive_strength".to_string());
            }
            self.materials.push(GltfMaterial {
                name,
                pbr_metallic_roughness: GltfPbrMetallicRoughness {
                    base_color_factor,
                    base_color_texture,
                    roughness_factor,
                    metallic_factor,
                    metallic_roughness_texture,
                },
                normal_texture,
                emissive_texture,
                emissive_factor,
                alpha_mode,
                alpha_cutoff,
                double_sided,
                extensions,
                extras,
            });
        }

        let slot_count = self.materials.len() as i32;
        for mesh in &mut self.meshes {
            for primitive in &mut mesh.primitives {
                if primitive.material_slot >= 0 && primitive.material_slot < slot_count {
                    primitive.material = Some(primitive.material_slot as u32);
                }
            }
        }
        Ok(())
    }

    fn finish(self, stats: GltfStats) -> GltfDocument {
        self.finish_with(stats, true)
    }

    fn finish_with(self, stats: GltfStats, pretty: bool) -> GltfDocument {
        let byte_length = self.bin.len() as u32;
        let uri = (!self.bin_uri.is_empty()).then_some(self.bin_uri);
        let root = GltfRoot {
            asset: self.asset,
            scene: 0,
            scenes: vec![GltfScene { nodes: vec![0] }],
            nodes: self.nodes,
            skins: self.skins,
            meshes: self.meshes,
            materials: self.materials,
            textures: self.textures,
            images: self.images,
            samplers: self.samplers,
            buffers: if byte_length == 0 {
                Vec::new()
            } else {
                vec![GltfBuffer { byte_length, uri }]
            },
            buffer_views: self.buffer_views,
            accessors: self.accessors,
            animations: self.animations,
            extensions_used: self.extensions_used,
            extensions: self.extensions,
        };
        let json = if pretty {
            serde_json::to_string_pretty(&root).expect("glTF JSON serialization")
        } else {
            serde_json::to_string(&root).expect("glTF JSON serialization")
        };
        GltfDocument {
            json,
            bin: self.bin,
            stats,
        }
    }
}

/// `#`, `?` and `%` cut a file name short or change it when read as a URI.
/// Everything else stays as it is.
fn buffer_uri(path: &str) -> String {
    path.replace('%', "%25")
        .replace('#', "%23")
        .replace('?', "%3F")
}

fn pack_glb(json_bytes: &[u8], bin_bytes: &[u8]) -> Vec<u8> {
    let json_pad = (4 - (json_bytes.len() % 4)) % 4;
    let json_chunk_len = json_bytes.len() + json_pad;
    let has_bin = !bin_bytes.is_empty();
    let bin_pad = if has_bin {
        (4 - (bin_bytes.len() % 4)) % 4
    } else {
        0
    };
    let bin_chunk_len = bin_bytes.len() + bin_pad;
    let total_len = 12 + 8 + json_chunk_len + if has_bin { 8 + bin_chunk_len } else { 0 };

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&0x4654_6C67u32.to_le_bytes()); // "glTF"
    out.extend_from_slice(&2u32.to_le_bytes()); // GLB v2
    out.extend_from_slice(&(total_len as u32).to_le_bytes());

    out.extend_from_slice(&(json_chunk_len as u32).to_le_bytes());
    out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes()); // "JSON"
    out.extend_from_slice(json_bytes);
    out.resize(out.len() + json_pad, b' ');

    if has_bin {
        out.extend_from_slice(&(bin_chunk_len as u32).to_le_bytes());
        out.extend_from_slice(&0x004E_4942u32.to_le_bytes()); // "BIN\0"
        out.extend_from_slice(bin_bytes);
        out.resize(out.len() + bin_pad, 0);
    }

    out
}

/// glTF requires unit-length normals. Source meshes sometimes carry zero
/// or unnormalized ones (degenerate UE2 static mesh triangles); those get
/// normalized, and a zero normal falls back to +Y.
fn unit_normal(n: [f32; 3]) -> [f32; 3] {
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if len.is_finite() && len > 1e-6 {
        [n[0] / len, n[1] / len, n[2] / len]
    } else {
        [0.0, 1.0, 0.0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::closure::CharacterSource;
    use crate::ir::material::IrMaterial;
    use crate::ir::{IrBone, IrMeshMaterial, IrMeshSection, IrTextureMip, IrVertex};

    fn animation_document(degrees: f32, times: &[f32], translate: bool) -> Document {
        let mut skeleton = IrSkeleton::new();
        skeleton.add_bone(crate::ir::IrBone::new("root", -1));
        let mut track = crate::ir::IrBoneTrack::new(0);
        track.times = times.to_vec();
        let (s, c) = (0.5 * degrees.to_radians()).sin_cos();
        // Opposite sign and non-unit length exercise normalization during export.
        track.rotations = vec![[0.0, 0.0, 0.0, 1.0], [0.0, 0.0, -2.0 * s, -2.0 * c]];
        if translate {
            track.translations = vec![[0.0; 3]; times.len()];
        }
        let mut seq = crate::ir::IrAnimSequence::new("turn");
        seq.tracks.push(track);
        let mut doc = Document::new(
            "turn.bin",
            METERS_PER_UU_UE45,
            ExportScaleMode::Physical,
            METERS_PER_UU_UE45,
        );
        doc.add_animation(&seq, &skeleton, &[]).unwrap();
        doc
    }

    fn accessor_floats(doc: &Document, index: u32) -> Vec<f32> {
        let accessor = &doc.accessors[index as usize];
        let view = &doc.buffer_views[accessor.buffer_view.unwrap() as usize];
        let start = view.byte_offset as usize;
        doc.bin[start..start + view.byte_length as usize]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&bytes| f32::from_le_bytes(bytes))
            .collect()
    }

    #[test]
    fn dense_rotation_shares_translation_times() {
        let doc = animation_document(10.0, &[0.0, 1.0], true);
        let samplers = &doc.animations[0].samplers;
        assert_eq!(samplers[0].input, samplers[1].input);
        assert_eq!(doc.accessors.len(), 3);
        assert_eq!(accessor_floats(&doc, samplers[0].input), [0.0, 1.0]);
    }

    #[test]
    fn sparse_rotation_only_writes_resampled_accessors() {
        let doc = animation_document(120.0, &[0.0, 1.0], false);
        assert_eq!(doc.accessors.len(), 2);
        assert!(doc.accessors[doc.animations[0].samplers[0].input as usize].count > 2);
    }

    #[test]
    fn short_translation_has_matching_time_count() {
        let mut ch = two_slot_character();
        ch.skeleton.add_bone(IrBone::new("root", -1));
        let mut track = crate::ir::IrBoneTrack::new(0);
        track.times = vec![0.0, 1.0];
        track.rotations = vec![[0.0, 0.0, 0.0, 1.0]; 2];
        track.translations.push([100.0, 0.0, 0.0]);
        let mut seq = crate::ir::IrAnimSequence::new("Turn");
        seq.tracks.push(track);
        ch.animations.push(seq);
        let (doc, _) =
            build_character_document(&ch, "turn.bin", ExportScaleMode::Physical).unwrap();
        let samplers = &doc.animations[0].samplers;
        assert_eq!(accessor_floats(&doc, samplers[0].input), [0.0, 1.0]);
        assert_eq!(accessor_floats(&doc, samplers[1].input), [0.0]);
        assert_eq!(accessor_floats(&doc, samplers[1].output), [1.0, 0.0, 0.0]);
    }

    #[test]
    fn drops_bone_keys_whose_times_do_not_rise() {
        let mut ch = two_slot_character();
        ch.skeleton.add_bone(IrBone::new("root", -1));
        ch.mesh.skeleton = ch.skeleton.clone();
        let mut track = IrBoneTrack::new(0);
        track.translations = vec![[0.0; 3], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]];
        let mut seq = crate::ir::IrAnimSequence::new("Move");
        seq.tracks.push(track);
        ch.animations.push(seq);
        for (times, kept) in [
            ([0.0, 0.0, 1.0], vec![0.0, 1.0]),
            ([1.0, 0.0, 2.0], vec![1.0, 2.0]),
            ([-1.0, 0.0, 1.0], vec![0.0, 1.0]),
            ([0.0, f32::NAN, 1.0], vec![0.0, 1.0]),
        ] {
            ch.animations[0].tracks[0].times = times.to_vec();
            let (doc, _) =
                build_character_document(&ch, "move.bin", ExportScaleMode::Physical).unwrap();
            let sampler = &doc.animations[0].samplers[0];
            assert_eq!(accessor_floats(&doc, sampler.input), kept);
            assert_eq!(accessor_floats(&doc, sampler.output).len(), kept.len() * 3);
        }
        ch.animations[0].tracks[0].times = vec![f32::NAN; 3];
        assert!(export_character(&ch, "move.bin").is_ok());
    }

    #[test]
    fn truncated_rotation_with_matching_count_keeps_distinct_times() {
        let doc = animation_document(20.0, &[0.0, 1.0, 2.0], true);
        let samplers = &doc.animations[0].samplers;
        assert_eq!(accessor_floats(&doc, samplers[0].input), [0.0, 0.5, 1.0]);
        assert_eq!(accessor_floats(&doc, samplers[1].input), [0.0, 1.0, 2.0]);
    }

    #[test]
    fn sparse_rotation_has_its_own_times_and_continuous_unit_keys() {
        let doc = animation_document(120.0, &[0.0, 1.0], true);
        let anim = &doc.animations[0];
        let sampler = |path| {
            let channel = anim
                .channels
                .iter()
                .find(|c| c.target.path == path)
                .unwrap();
            &anim.samplers[channel.sampler as usize]
        };
        let rotation = sampler("rotation");
        let translation = sampler("translation");
        assert_ne!(rotation.input, translation.input);
        assert_eq!(accessor_floats(&doc, translation.input), [0.0, 1.0]);
        let times = accessor_floats(&doc, rotation.input);
        assert!(times.len() > 2 && times.windows(2).all(|t| t[0] < t[1]));
        let values = accessor_floats(&doc, rotation.output);
        let keys = values.as_chunks::<4>().0;
        assert_eq!(keys.len(), times.len());
        for q in keys {
            assert!((q.iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 1e-6);
        }
        for pair in keys.windows(2) {
            let dot: f32 = pair[0].iter().zip(pair[1]).map(|(a, b)| a * b).sum();
            assert!(dot >= 0.0 && 2.0 * dot.min(1.0).acos() <= MAX_ROTATION_STEP_RAD);
        }
        assert!((keys.last().unwrap()[1] + 60.0_f32.to_radians().sin()).abs() < 1e-6);
    }

    #[test]
    fn standard_rotation_swaps_yz_and_reverses_the_rotation_axis() {
        assert_eq!(
            transform_rotation([0.1, 0.2, 0.3, 0.9]),
            [-0.1, -0.3, -0.2, 0.9]
        );
    }

    fn two_slot_character() -> IrCharacter {
        let mut character = IrCharacter::new("Test");
        for [x, y] in [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]] {
            character
                .mesh
                .add_vertex(IrVertex::new([x, y, 0.0], [x, y]));
        }
        character.mesh.indices = vec![0, 1, 2, 0, 2, 3];
        character.mesh.materials = vec![IrMeshMaterial::default(), IrMeshMaterial::default()];
        character.mesh.sections = vec![
            IrMeshSection {
                material_index: 0,
                first_index: 0,
                index_count: 3,
            },
            IrMeshSection {
                material_index: 1,
                first_index: 3,
                index_count: 3,
            },
        ];
        character
    }

    fn one_pixel_texture(name: &str) -> IrTexture {
        let mut texture = IrTexture::new(name);
        texture
            .push_mip(IrTextureMip::new(1, 1, vec![255, 255, 255, 255]).unwrap())
            .unwrap();
        texture
    }

    fn two_slot_closure() -> CharacterClosure {
        let mut closure = CharacterClosure::new(
            CharacterSource::Ue2Package {
                path: "Test.ukx".into(),
                package_name: "Test".into(),
                object_name: None,
            },
            two_slot_character(),
        );
        closure.materials = vec![Some(IrMaterial::new("Mat0")), None];
        closure.textures = vec![Some(one_pixel_texture("Tex0")), None];
        closure
    }

    #[test]
    fn unicode_names_use_distinct_png_paths() {
        let mut closure = two_slot_closure();
        let mut dark = one_pixel_texture("écran");
        dark.mips[0].pixels[0] = 0;
        closure.textures = vec![Some(one_pixel_texture("Écran")), Some(dark)];
        let files = closure_texture_files(&closure);
        assert_ne!(files[0].0.to_uppercase(), files[1].0.to_uppercase());
        let doc = export_closure(&closure, "char.bin", "textures").unwrap();
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        for (i, (name, _)) in files.iter().enumerate() {
            assert_eq!(json["images"][i]["uri"], format!("textures/{name}"));
        }
    }

    #[test]
    fn buffer_uri_escapes_literal_filenames() {
        let doc = export_mesh(&two_slot_character().mesh, "dir/Hero(1)+#2 ?%.bin").unwrap();
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        assert_eq!(json["buffers"][0]["uri"], "dir/Hero(1)+%232 %3F%25.bin");
    }

    #[test]
    fn namesake_images_keep_distinct_pixels_and_matching_png_uris() {
        let mut closure = two_slot_closure();
        let white = one_pixel_texture("Wall");
        let mut red = white.clone();
        red.mips[0].pixels = vec![255, 0, 0, 255];
        closure.textures = vec![Some(white.clone()), Some(red)];
        closure.normal_textures = vec![Some(white), Some(one_pixel_texture("Wall_1"))];
        let files = closure_texture_files(&closure);
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].0, "Wall.png");
        assert_eq!(files[1].0, "Wall_1.png");
        assert_eq!(files[2].0, "Wall_1_1.png");
        assert_eq!(files[1].1.mips[0].pixels, [255, 0, 0, 255]);
        let doc = export_closure(&closure, "char.bin", "textures").unwrap();
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        for (i, (file, _)) in files.iter().enumerate() {
            assert_eq!(json["images"][i]["uri"], format!("textures/{file}"));
            assert_eq!(json["textures"][i]["source"], i);
        }
        let mats = &json["materials"];
        assert_eq!(mats[0]["normalTexture"]["index"], 0);
        assert_eq!(
            mats[1]["pbrMetallicRoughness"]["baseColorTexture"]["index"],
            1
        );
        assert_eq!(mats[1]["normalTexture"]["index"], 2);
    }

    #[test]
    fn export_closure_builds_one_material_per_slot() {
        let closure = two_slot_closure();
        let doc = export_closure(&closure, "char.bin", "textures").expect("export closure");
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();

        assert_eq!(json["materials"].as_array().unwrap().len(), 2);
        let images = json["images"].as_array().unwrap();
        assert_eq!(images.len(), 1);
        assert!(images[0]["uri"].as_str().unwrap().starts_with("textures/"));

        let primitives = json["meshes"][0]["primitives"].as_array().unwrap();
        assert_eq!(primitives[0]["material"], 0);
        assert_eq!(primitives[1]["material"], 1);
    }

    #[test]
    fn export_closure_emits_mask_cutoff_double_sided_and_emissive() {
        let mut closure = two_slot_closure();
        let mut mask_mat = IrMaterial::new("LeafMask");
        mask_mat.blend_mode = BlendMode::Masked;
        mask_mat.alpha_cutoff = 0.25;
        mask_mat.two_sided = true;

        let mut glow_mat = IrMaterial::new("UnlitGlow");
        glow_mat.unlit = true;

        closure.materials = vec![Some(mask_mat), Some(glow_mat)];
        closure.textures = vec![
            Some(one_pixel_texture("LeafTex")),
            Some(one_pixel_texture("GlowTex")),
        ];
        let doc = export_closure(&closure, "char.bin", "textures").expect("export closure");
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        let mats = json["materials"].as_array().unwrap();
        assert_eq!(mats[0]["alphaMode"], "MASK");
        assert!((mats[0]["alphaCutoff"].as_f64().unwrap() - 0.25).abs() < 1e-6);
        assert_eq!(mats[0]["doubleSided"], true);
        assert!(mats[0].get("emissiveFactor").is_none());

        assert_eq!(mats[1]["alphaMode"], "OPAQUE");
        assert!(mats[1].get("alphaCutoff").is_none());
        assert_eq!(
            mats[1]["emissiveFactor"],
            serde_json::json!([1.0, 1.0, 1.0])
        );
        assert!(mats[1]["emissiveTexture"]["index"].is_number());

        // Lit shader with separate emissive_map must not reuse base_color_texture as emissiveTexture.
        let mut lit_glow = IrMaterial::new("LitWithGlowMap");
        lit_glow.emissive_map = Some("GlowMask".into());
        lit_glow.emissive_color = [1.0; 4];
        closure.materials = vec![Some(lit_glow)];
        closure.textures = vec![Some(one_pixel_texture("DiffuseTex"))];
        let doc = export_closure(&closure, "char.bin", "textures").expect("export closure");
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        let m0 = &json["materials"][0];
        assert!(m0.get("emissiveTexture").is_none());
        assert!(m0.get("emissiveFactor").is_none());
    }

    #[test]
    fn export_closure_writes_glow_maps_as_emissive_textures() {
        let mut closure = two_slot_closure();
        let mut glow_mat = IrMaterial::new("Skin");
        glow_mat.emissive_map = Some("Skin_E_Glow".into());
        closure.materials = vec![Some(glow_mat), None];
        closure.emissive_textures = vec![Some(one_pixel_texture("Skin_E_Glow")), None];
        let doc = export_closure(&closure, "char.bin", "textures").expect("export closure");
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        let m0 = &json["materials"][0];
        let glow = m0["emissiveTexture"]["index"].as_u64().unwrap() as usize;
        let base = m0["pbrMetallicRoughness"]["baseColorTexture"]["index"]
            .as_u64()
            .unwrap() as usize;
        assert_ne!(glow, base);
        assert_eq!(m0["emissiveFactor"], serde_json::json!([1.0, 1.0, 1.0]));
        let source = json["textures"][glow]["source"].as_u64().unwrap() as usize;
        let uri = json["images"][source]["uri"].as_str().unwrap();
        let files: Vec<String> = closure_texture_files(&closure)
            .into_iter()
            .map(|(f, _)| format!("textures/{f}"))
            .collect();
        assert!(files.iter().any(|f| f == uri), "{uri} not in {files:?}");

        // HDR glow colours (UT3 uses up to 10) go in emissive_strength.
        closure.materials[0].as_mut().unwrap().emissive_color = [8.0, 2.0, 1.0, 1.0];
        let doc = export_closure(&closure, "char.bin", "textures").expect("export closure");
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        let m0 = &json["materials"][0];
        assert_eq!(m0["emissiveFactor"], serde_json::json!([1.0, 0.25, 0.125]));
        assert_eq!(
            m0["extensions"]["KHR_materials_emissive_strength"]["emissiveStrength"],
            8.0
        );
        assert_eq!(
            json["extensionsUsed"],
            serde_json::json!(["KHR_materials_emissive_strength"])
        );
    }

    #[test]
    fn sectionless_quad_keeps_both_triangles() {
        let mut mesh = two_slot_character().mesh;
        mesh.sections.clear();
        let doc = export_mesh(&mesh, "quad.bin").unwrap();
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        let prim = &json["meshes"][0]["primitives"][0];
        assert!(prim["attributes"]["TEXCOORD_0"].is_number());
        assert!(prim["attributes"]["NORMAL"].is_number());
        let indices = prim["indices"].as_u64().unwrap() as usize;
        assert_eq!(json["accessors"][indices]["count"], 6);
        let ase = crate::export::ase::export_ase(&mesh, &[], &[]);
        assert!(ase.contains("*MESH_NUMFACES 2"));
        assert!(ase.contains("*MESH_FACE 1:\tA: 0\tB: 2\tC: 3"));
    }

    #[test]
    fn empty_sections_do_not_create_accessors() {
        let mut closure = two_slot_closure();
        let sections = &mut closure.character.mesh.sections;
        sections[0].index_count = 0;
        sections.push(IrMeshSection {
            first_index: 99,
            ..sections[1]
        });
        let doc = export_closure(&closure, "quad.bin", "textures").unwrap();
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        let primitives = json["meshes"][0]["primitives"].as_array().unwrap();
        assert_eq!(primitives.len(), 1);
        assert_eq!(primitives[0]["material"], 1);
        assert!(json["accessors"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["count"] != 0));
        assert!(json["bufferViews"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["byteLength"] != 0));
    }

    #[test]
    fn skin_names_only_a_unique_root() {
        let mut ch = two_slot_character();
        ch.mesh.vertices[0].influences.push(crate::ir::IrInfluence {
            bone: 0,
            weight: 1.0,
        });
        let scene = |ch: &IrCharacter| {
            let doc = export_character(ch, "skin.bin").unwrap();
            serde_json::from_str::<serde_json::Value>(&doc.json).unwrap()
        };
        let json = scene(&ch);
        assert!(json.get("skins").is_none());
        assert!(json["nodes"][0].get("skin").is_none());
        assert!(json["nodes"][0].get("children").is_none());
        let attrs = &json["meshes"][0]["primitives"][0]["attributes"];
        assert!(attrs.get("JOINTS_0").is_none() && attrs.get("WEIGHTS_0").is_none());
        ch.skeleton.add_bone(IrBone::new("child", 1));
        ch.skeleton.add_bone(IrBone::new("root", -1));
        assert_eq!(scene(&ch)["skins"][0]["skeleton"], 2);
        ch.skeleton.add_bone(IrBone::new("other", -1));
        let json = scene(&ch);
        assert!(json["skins"][0].get("skeleton").is_none());
        assert_eq!(json["nodes"][0]["children"], serde_json::json!([2, 3]));
    }

    #[test]
    fn unweighted_vertices_follow_bone_zero() {
        let mut ch = two_slot_character();
        ch.skeleton.add_bone(IrBone::new("root", -1));
        ch.skeleton.add_bone(IrBone::new("child", 0));
        for weighted in [true, false] {
            ch.mesh.vertices[0].influences = if weighted {
                vec![crate::ir::IrInfluence {
                    bone: 1,
                    weight: 1.0,
                }]
            } else {
                vec![]
            };
            let (doc, _) =
                build_character_document(&ch, "skin.bin", ExportScaleMode::Physical).unwrap();
            let attrs = &doc.meshes[0].primitives[0].attributes;
            assert_eq!(
                accessor_floats(&doc, attrs["WEIGHTS_0"]),
                [1.0, 0.0, 0.0, 0.0].repeat(4)
            );
            let joints = &doc.accessors[attrs["JOINTS_0"] as usize];
            let start = doc.buffer_views[joints.buffer_view.unwrap() as usize].byte_offset as usize;
            assert_eq!(doc.bin[start], u8::from(weighted));
            assert_eq!(&doc.bin[start + 1..start + 32], &[0; 31]);
        }
    }

    #[test]
    fn bind_matrices_follow_later_parents_and_reject_cycles() {
        let mut ch = two_slot_character();
        ch.skeleton.add_bone(IrBone::new("root", -1));
        ch.skeleton.add_bone(IrBone::new("tip", 2));
        ch.skeleton.add_bone(IrBone::new("arm", 0));
        ch.skeleton.bones[1].bind_translation[0] = 1.0;
        ch.skeleton.bones[2].bind_translation[0] = 10.0;
        ch.mesh.vertices[0].influences.push(crate::ir::IrInfluence {
            bone: 1,
            weight: 1.0,
        });
        let (doc, _) =
            build_character_document(&ch, "bind.bin", ExportScaleMode::Physical).unwrap();
        let matrices = accessor_floats(&doc, doc.skins[0].inverse_bind_matrices.unwrap());
        assert!((matrices[16 + 12] + 0.11).abs() < 1e-6);
        let fbx = |ch: &IrCharacter| {
            crate::export::fbx::export_character(
                ch,
                &[],
                false,
                crate::export::fbx::FbxFormat::Ascii,
            )
        };
        let text = String::from_utf8(fbx(&ch).unwrap()).unwrap();
        assert!(text.contains("C: \"OO\",4,5"));
        assert!(text
            .split_once("TransformLink:")
            .unwrap()
            .1
            .lines()
            .nth(1)
            .unwrap()
            .ends_with(",11,0,0,1"));
        for invalid in [1, 99] {
            ch.skeleton.bones[2].parent = invalid;
            assert!(export_character(&ch, "bind.bin").is_err());
            assert!(fbx(&ch).is_err());
        }
    }

    #[test]
    fn nonunit_bind_rotations_match_normalized_binds() {
        let mut ch = two_slot_character();
        ch.skeleton.add_bone(IrBone::new("root", -1));
        ch.mesh.vertices[0].influences.push(crate::ir::IrInfluence {
            bone: 0,
            weight: 1.0,
        });
        let mut bind = |q| {
            ch.skeleton.bones[0].bind_rotation = q;
            let (doc, _) =
                build_character_document(&ch, "bind.bin", ExportScaleMode::Physical).unwrap();
            let matrices = accessor_floats(&doc, doc.skins[0].inverse_bind_matrices.unwrap());
            let fbx = crate::export::fbx::export_character(
                &ch,
                &[],
                false,
                crate::export::fbx::FbxFormat::Ascii,
            )
            .unwrap();
            (doc.nodes[1].rotation, matrices, fbx)
        };
        let h = std::f32::consts::FRAC_1_SQRT_2;
        assert_eq!(bind([0.0, 0.0, 1.0, 1.0]), bind([0.0, 0.0, h, h]));
        assert_eq!(bind([0.0; 4]), bind([0.0, 0.0, 0.0, 1.0]));
        let near_unit = [0.0, 0.0, 0.0, 0.999999];
        assert_eq!(bind(near_unit).0, Some(transform_rotation(near_unit)));
    }

    #[test]
    fn bind_scale_matches_inverse_bind_matrix() {
        let mut character = two_slot_character();
        let mut root = crate::ir::IrBone::new("root", -1);
        root.bind_scale = [1.0, 2.0, 0.5];
        character.skeleton.add_bone(root);
        character
            .skeleton
            .add_bone(crate::ir::IrBone::new("child", 0));
        let (doc, _) =
            build_character_document(&character, "char.bin", ExportScaleMode::Physical).unwrap();
        assert_eq!(doc.nodes[1].scale, Some([1.0, 0.5, 2.0]));
        assert_eq!(doc.nodes[2].scale, None);
        let matrices = accessor_floats(&doc, doc.skins[0].inverse_bind_matrices.unwrap());
        let mut inverse = IDENTITY;
        inverse[5] = 2.0;
        inverse[10] = 0.5;
        assert_eq!(matrices, inverse.repeat(2));
    }

    #[test]
    fn squash_and_stretch_uses_matching_times_and_unitless_keys() {
        use crate::ir::{IrAnimSequence, IrBone, IrBoneTrack};
        let mut character = two_slot_character();
        character.skeleton.add_bone(IrBone::new("root", -1));
        let mut seq = IrAnimSequence::new("Squash");
        let mut track = IrBoneTrack::new(0);
        track.times = vec![0.0, 1.0];
        track.translations = vec![[0.0; 3]; 2];
        track.scales = vec![[1.0; 3], [1.0, 2.0, 0.5]];
        seq.tracks.push(track);
        character.animations.push(seq);
        for count in [2, 3] {
            let track = &mut character.animations[0].tracks[0];
            track.times.resize(count, 2.0);
            track.translations.resize(count, [0.0; 3]);
            let (doc, _) =
                build_character_document(&character, "char.bin", ExportScaleMode::Physical)
                    .unwrap();
            let anim = &doc.animations[0];
            let channel = anim
                .channels
                .iter()
                .find(|c| c.target.path == "scale")
                .unwrap();
            let sampler = &anim.samplers[channel.sampler as usize];
            assert_eq!(sampler.input == anim.samplers[0].input, count == 2);
            assert_eq!(accessor_floats(&doc, sampler.input), [0.0, 1.0]);
            assert_eq!(
                accessor_floats(&doc, sampler.output),
                [1.0, 1.0, 1.0, 1.0, 0.5, 2.0]
            );
        }
        character.animations[0].tracks[0].scales.fill([1.0; 3]);
        let (doc, _) =
            build_character_document(&character, "char.bin", ExportScaleMode::Physical).unwrap();
        assert_eq!(doc.animations[0].channels.len(), 1);
    }

    #[test]
    fn curve_only_animation_packs_morph_weights_and_keeps_auxiliary_curves() {
        use crate::ir::{IrAnimSequence, IrCurveInterp, IrCurveKey, IrFloatCurve, IrMorphTarget};

        let mut character = two_slot_character();
        character.mesh.morph_targets = vec![
            IrMorphTarget::new("Smile"),
            IrMorphTarget::new("Unused"),
            IrMorphTarget::new("Blink"),
        ];
        let curve = |name: &str, end, interp| IrFloatCurve {
            name: name.into(),
            flags: 7,
            keys: [0.0, end]
                .into_iter()
                .map(|time| IrCurveKey {
                    time,
                    value: time,
                    arrive_tangent: 0.0,
                    leave_tangent: 0.0,
                    interp,
                })
                .collect(),
        };
        let mut seq = IrAnimSequence::new("Face");
        seq.rate = 2.0;
        seq.curves = vec![
            curve("BLINK", 0.25, IrCurveInterp::Linear),
            curve("smile", 1.0, IrCurveInterp::Cubic),
            curve("Speed", 1.0, IrCurveInterp::Linear),
        ];
        character.animations.push(seq);
        let doc = export_character(&character, "char.bin").unwrap();
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        let anim = &json["animations"][0];
        assert_eq!(
            anim["channels"],
            serde_json::json!([{"sampler": 0, "target": {"node": 0, "path": "weights"}}])
        );
        assert_eq!(anim["samplers"][0]["interpolation"], "LINEAR");
        let scalars = |field: &str| {
            let index = anim["samplers"][0][field].as_u64().unwrap() as usize;
            let accessor = &json["accessors"][index];
            assert_eq!(accessor["type"], "SCALAR");
            let view = &json["bufferViews"][accessor["bufferView"].as_u64().unwrap() as usize];
            let offset = view["byteOffset"].as_u64().unwrap() as usize;
            let count = accessor["count"].as_u64().unwrap() as usize;
            doc.bin[offset..offset + count * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&bytes| f32::from_le_bytes(bytes))
                .collect::<Vec<_>>()
        };
        assert_eq!(scalars("input"), [0.0, 0.25, 0.5, 1.0]);
        assert_eq!(
            scalars("output"),
            [0.0, 0.0, 0.0, 0.15625, 0.0, 0.25, 0.5, 0.0, 0.25, 1.0, 0.0, 0.25]
        );
        assert_eq!(
            anim["extras"]["unrealizer_curves"],
            serde_json::json!([{"name": "Speed", "flags": 7, "times": [0.0, 1.0], "values": [0.0, 1.0]}])
        );
    }

    #[test]
    fn character_distances_share_one_scale() {
        use crate::ir::{IrAnimSequence, IrBone, IrBoneTrack, IrMorphTarget, IrSocket, IrVertex};

        let mut character = IrCharacter::new("Test");
        character.mesh.meters_per_uu = 0.02;
        let offset = [100.0, 0.0, 0.0];
        let mut root = IrBone::new("root", -1);
        root.bind_translation = offset;
        character.skeleton.add_bone(root);
        character.mesh.add_vertex(IrVertex::new(offset, [0.0; 2]));
        character.mesh.morph_targets.push(IrMorphTarget {
            name: "Move".into(),
            position_deltas: vec![offset],
        });
        character.mesh.sockets.push(IrSocket {
            name: "Socket".into(),
            bone: 0,
            translation: offset,
            rotation: [0.0, 0.0, 0.0, 1.0],
        });
        let mut track = IrBoneTrack::new(0);
        track.times.push(0.0);
        track.translations.push(offset);
        let mut seq = IrAnimSequence::new("Move");
        seq.tracks.push(track);
        character.animations.push(seq);

        for (mode, distance) in [
            (ExportScaleMode::Physical, 2.0),
            (ExportScaleMode::RawUu, 1.0),
        ] {
            let (doc, _) = build_character_document(&character, "c.bin", mode).unwrap();
            let value = |index: u32, component: usize| {
                let accessor = &doc.accessors[index as usize];
                let view = &doc.buffer_views[accessor.buffer_view.unwrap() as usize];
                let at =
                    (view.byte_offset + accessor.byte_offset.unwrap_or(0)) as usize + 4 * component;
                f32::from_le_bytes(doc.bin[at..at + 4].try_into().unwrap())
            };
            let primitive = &doc.meshes[0].primitives[0];
            assert_eq!(value(primitive.attributes["POSITION"], 0), distance);
            assert_eq!(value(primitive.targets[0]["POSITION"], 0), distance);
            assert_eq!(doc.nodes[1].translation, Some([distance, 0.0, 0.0]));
            assert_eq!(doc.nodes[2].translation, doc.nodes[1].translation);
            assert_eq!(
                value(doc.skins[0].inverse_bind_matrices.unwrap(), 12),
                -distance
            );
            assert_eq!(value(doc.animations[0].samplers[0].output, 0), distance);
        }
    }

    #[test]
    fn two_tracks_for_one_bone_get_one_channel_per_path() {
        use crate::ir::{IrAnimSequence, IrBone, IrBoneTrack};
        let mut character = two_slot_character();
        character.skeleton.add_bone(IrBone::new("root", -1));
        character.skeleton.add_bone(IrBone::new("arm", 0));
        let track = || IrBoneTrack {
            bone: 1,
            times: vec![0.0],
            rotations: vec![[0.0, 0.0, 0.0, 1.0]],
            translations: vec![[0.0, 0.0, 0.0]],
            scales: Vec::new(),
        };
        let mut seq = IrAnimSequence::new("Idle");
        seq.tracks = vec![track(), track()];
        character.animations.push(seq);
        let doc = export_character(&character, "char.bin").unwrap();
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        let channels = json["animations"][0]["channels"].as_array().unwrap();
        let mut targets: Vec<String> = channels.iter().map(|c| c["target"].to_string()).collect();
        let total = targets.len();
        targets.sort();
        targets.dedup();
        assert_eq!((total, targets.len()), (2, 2), "{channels:?}");
    }

    #[test]
    fn delegated_exports_restore_the_physical_default() {
        let mut mesh = IrSkeletalMesh::new("World");
        mesh.meters_per_uu = 0.02;
        let scene = || {
            let doc = export_level(
                "Map",
                std::slice::from_ref(&mesh),
                &[],
                &[],
                &[],
                &[],
                &[],
                "m.bin",
                "tex",
            )
            .unwrap();
            let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
            json["asset"]["extras"]["unrealizer_scale_mode"].clone()
        };
        with_default_scale(ExportScaleMode::RawUu, || {
            assert_eq!(scene(), "raw");
            assert_eq!(
                with_default_scale(ExportScaleMode::Physical, scene),
                "physical"
            );
            assert_eq!(scene(), "raw");
        });
        assert_eq!(scene(), "physical");
    }

    #[test]
    fn placed_skin_statistics_count_geometry_once_across_instances() {
        let mut mesh = IrSkeletalMesh::new("Shared");
        let mut vertex = crate::ir::IrVertex::new([0.0; 3], [0.0; 2]);
        vertex.influences = (0..5)
            .map(|bone| crate::ir::IrInfluence { bone, weight: 0.2 })
            .collect();
        mesh.vertices = vec![vertex; 3];
        mesh.indices = vec![0, 1, 2];
        let actors = ["A", "B"].map(|name| (crate::ir::IrActor::new(name, "Actor"), Some(0)));
        let doc = export_level(
            "Map",
            &[],
            &[mesh],
            &actors,
            &[],
            &[],
            &[],
            "map.bin",
            "tex",
        )
        .unwrap();
        assert_eq!(doc.stats.reduced_vertices, 3);
        assert_eq!((doc.stats.vertex_count, doc.stats.index_count), (3, 3));
    }

    #[test]
    fn level_with_nothing_in_it_writes_no_empty_arrays() {
        let doc = export_level(
            "SniperTracer",
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            "s.bin",
            "textures",
        )
        .unwrap();
        assert!(doc.bin.is_empty());
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        for key in ["buffers", "bufferViews", "accessors", "meshes"] {
            assert!(json.get(key).is_none(), "{key} should be left out: {json}");
        }
    }

    #[test]
    fn export_character_has_no_materials_key() {
        let character = two_slot_character();
        let doc = export_character(&character, "char.bin").expect("export character");
        assert!(!doc.json.contains("\"materials\""));
    }

    #[test]
    fn normals_are_written_unit_length() {
        assert_eq!(unit_normal([0.0, 0.0, 0.0]), [0.0, 1.0, 0.0]);
        assert_eq!(unit_normal([0.0, 2.0, 0.0]), [0.0, 1.0, 0.0]);
    }

    #[test]
    fn skin_weights_merge_duplicates_keep_four_and_normalize() {
        use crate::ir::{IrInfluence, IrVertex};
        let mut mesh = IrSkeletalMesh::new("W");
        let mut v = IrVertex::new([0.0; 3], [0.0; 2]);
        for (bone, weight) in [(1, 0.2), (2, 0.1), (1, 0.2), (3, 0.1), (4, 0.05), (5, 0.02)] {
            v.influences.push(IrInfluence { bone, weight });
        }
        mesh.add_vertex(v);
        mesh.indices = vec![0, 0, 0];
        mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        });
        let doc = export_mesh(&mesh, "w.bin").unwrap();
        assert_eq!(doc.stats.reduced_vertices, 1);
        assert!((doc.stats.max_dropped_weight - 0.02 / 0.67).abs() < 1e-7);
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        let prim = &json["meshes"][0]["primitives"][0]["attributes"];
        let read = |acc: u64, size: usize| {
            let a = &json["accessors"][acc as usize];
            let view = &json["bufferViews"][a["bufferView"].as_u64().unwrap() as usize];
            let off = view["byteOffset"].as_u64().unwrap() as usize;
            doc.bin[off..off + size].to_vec()
        };
        let j = read(prim["JOINTS_0"].as_u64().unwrap(), 8);
        let joints: Vec<u16> = j
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(joints, vec![1, 2, 3, 4]);
        let w = read(prim["WEIGHTS_0"].as_u64().unwrap(), 16);
        let weights: Vec<f32> = w
            .chunks(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        assert!((weights.iter().sum::<f32>() - 1.0).abs() < 1e-6);
        assert!((weights[0] - 0.4 / 0.65).abs() < 1e-6);
    }

    #[test]
    fn invalid_joint_indices_and_weights_cannot_corrupt_gltf() {
        let mut ch = two_slot_character();
        ch.skeleton.add_bone(IrBone::new("root", -1));
        for (bone, weight) in [(1, 1.0), (0, f32::NAN), (0, -1.0), (0, f32::INFINITY)] {
            ch.mesh.vertices[0].influences = vec![crate::ir::IrInfluence { bone, weight }];
            assert!(export_character(&ch, "bad.bin").is_err());
        }
        ch.mesh.vertices[0].influences = vec![crate::ir::IrInfluence {
            bone: 65536,
            weight: 1.0,
        }];
        assert!(export_mesh(&ch.mesh, "bad.bin").is_err());
        ch.mesh.vertices[0].influences[0].weight = 0.0;
        assert!(export_character(&ch, "ok.bin")
            .unwrap()
            .stats
            .skin_loss_message()
            .is_none());
    }

    #[test]
    fn rotator_quat_matches_axis_swapped_rotation() {
        // Rotate Unreal +X by the rotator, then swap to glTF; must equal the
        // glTF quaternion applied to glTF(+X).
        let rot_q = |q: [f32; 4], v: [f32; 3]| {
            let m = crate::ir::math::quat_to_matrix(q);
            [
                m[0] * v[0] + m[4] * v[1] + m[8] * v[2],
                m[1] * v[0] + m[5] * v[1] + m[9] * v[2],
                m[2] * v[0] + m[6] * v[1] + m[10] * v[2],
            ]
        };
        for rotator in [
            [0, 16384, 0],
            [4000, -9000, 1200],
            [16384, 0, 0],
            [0, 0, -16384],
        ] {
            let axes = crate::ir::math::rotator_axes(rotator[0], rotator[1], rotator[2]);
            let q = rotator_to_gltf_quat(rotator);
            for v in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]] {
                let u = crate::ir::math::rotate_by_axes(&axes, v);
                let want = [u[0], u[2], u[1]];
                let got = rot_q(q, [v[0], v[2], v[1]]);
                for k in 0..3 {
                    assert!(
                        (want[k] - got[k]).abs() < 1e-5,
                        "{rotator:?} {v:?}: {got:?} != {want:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn export_level_with_lights_emits_khr_lights_punctual_and_aligns_minus_z() {
        use crate::ir::{IrLight, IrLightKind};

        let rot_q = |q: [f32; 4], v: [f32; 3]| {
            let m = crate::ir::math::quat_to_matrix(q);
            [
                m[0] * v[0] + m[4] * v[1] + m[8] * v[2],
                m[1] * v[0] + m[5] * v[1] + m[9] * v[2],
                m[2] * v[0] + m[6] * v[1] + m[10] * v[2],
            ]
        };
        // Unreal +X rotated by actor -> glTF (x, z, y) must equal glTF -Z rotated by light_rotator_to_gltf_quat.
        for (rot, expected_gltf_dir) in [
            ([0, 0, 0], [1.0f32, 0.0, 0.0]),
            ([0, 16384, 0], [0.0, 0.0, 1.0]),
            ([-16384, 0, 0], [0.0, -1.0, 0.0]),
        ] {
            let got = rot_q(light_rotator_to_gltf_quat(rot), [0.0, 0.0, -1.0]);
            for k in 0..3 {
                assert!(
                    (got[k] - expected_gltf_dir[k]).abs() < 1e-5,
                    "rot={rot:?}: got={got:?} expected={expected_gltf_dir:?}"
                );
            }
        }

        let lights = vec![
            IrLight {
                name: "Point_0".into(),
                class: "PointLight".into(),
                kind: IrLightKind::Point,
                location: [100.0, 200.0, 300.0],
                rotation: [0, 0, 0],
                color: [1.0, 0.5, 0.25],
                intensity: 4.0,
                radius: 500.0,
                inner_cone_deg: 0.0,
                outer_cone_deg: 0.0,
                lower_color: None,
                lower_brightness: None,
            },
            IrLight {
                name: "Spot_0".into(),
                class: "SpotLight".into(),
                kind: IrLightKind::Spot,
                location: [0.0, 0.0, 100.0],
                rotation: [-16384, 0, 0],
                color: [0.5, 0.5, 1.0],
                intensity: 10.0,
                radius: 2000.0,
                inner_cone_deg: 95.0,
                outer_cone_deg: 120.0,
                lower_color: None,
                lower_brightness: None,
            },
            IrLight {
                name: "Sky_0".into(),
                class: "SkyLight".into(),
                kind: IrLightKind::Sky,
                location: [0.0, 0.0, 0.0],
                rotation: [0, 0, 0],
                color: [0.2, 0.3, 0.4],
                intensity: 1.0,
                radius: 0.0,
                inner_cone_deg: 0.0,
                outer_cone_deg: 0.0,
                lower_color: Some([0.1, 0.1, 0.1]),
                lower_brightness: Some(0.2),
            },
        ];
        let mut actor = crate::ir::IrActor::new("Actor", "Test");
        actor.location = lights[0].location;
        actor.draw_scale = 3.0;
        let level = IrLevel {
            name: "Map".into(),
            meters_per_uu: 0.02,
            lights,
            actors: vec![actor],
            ..Default::default()
        };
        for (mode, label, units, range, position) in [
            (
                ExportScaleMode::Physical,
                "physical",
                0.02,
                10.0,
                [2.0, 6.0, 4.0],
            ),
            (ExportScaleMode::RawUu, "raw", 0.01, 5.0, [1.0, 3.0, 2.0]),
        ] {
            let doc = export_level_with_scale(&level, "m.bin", "tex", mode).unwrap();
            let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
            let extras = &json["asset"]["extras"];
            assert_eq!(extras["unrealizer_scale_mode"], label);
            assert!((extras["unrealizer_meters_per_uu"].as_f64().unwrap() - units).abs() < 1e-7);
            assert_eq!(json["nodes"][1]["translation"], serde_json::json!(position));
            assert_eq!(json["nodes"][2]["translation"], serde_json::json!(position));
            assert_eq!(
                json["nodes"][1]["scale"],
                serde_json::json!([3.0, 3.0, 3.0])
            );
            assert_eq!(
                json["extensionsUsed"],
                serde_json::json!(["KHR_lights_punctual"])
            );
            let khr_lights = json["extensions"]["KHR_lights_punctual"]["lights"]
                .as_array()
                .unwrap();
            // SkyLight is kept out of KHR_lights_punctual (no punctual glTF equivalent).
            assert_eq!(khr_lights.len(), 2);
            assert_eq!(khr_lights[0]["type"], "point");
            assert_eq!(khr_lights[0]["range"], range);
            assert_eq!(khr_lights[1]["type"], "spot");
            let inner = khr_lights[1]["spot"]["innerConeAngle"].as_f64().unwrap();
            let outer = khr_lights[1]["spot"]["outerConeAngle"].as_f64().unwrap();
            assert!(inner >= 0.0 && inner < outer && outer <= std::f64::consts::FRAC_PI_2);
        }
    }

    #[test]
    fn out_of_range_material_factors_stay_valid_gltf() {
        let mut high = IrMaterial::new("High");
        high.blend_mode = BlendMode::Masked;
        high.base_color_tint = [4.0, -1.0, 0.5, 2.0];
        high.roughness = 3.0;
        high.metallic = -2.0;
        high.alpha_cutoff = 1.5;
        high.emissive_color = [8.0, -3.0, 2.0, 1.0];

        let mut broken = IrMaterial::new("NonFinite");
        broken.blend_mode = BlendMode::Masked;
        broken.base_color_tint = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN];
        broken.roughness = f32::NAN;
        broken.metallic = f32::INFINITY;
        broken.alpha_cutoff = f32::NAN;
        broken.emissive_color = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0];

        let mut closure = two_slot_closure();
        closure.materials = vec![Some(high), Some(broken)];
        closure.textures = vec![None, None];
        let doc = export_closure(&closure, "char.bin", "textures").expect("export closure");
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();

        let high = &json["materials"][0];
        let pbr = &high["pbrMetallicRoughness"];
        assert_eq!(
            pbr["baseColorFactor"],
            serde_json::json!([1.0, 0.0, 0.5, 1.0])
        );
        assert_eq!(pbr["roughnessFactor"], 1.0);
        assert_eq!(pbr["metallicFactor"], 0.0);
        assert_eq!(high["alphaCutoff"], 1.5);
        assert_eq!(high["emissiveFactor"], serde_json::json!([1.0, 0.0, 0.25]));
        assert_eq!(
            high["extensions"]["KHR_materials_emissive_strength"]["emissiveStrength"],
            8.0
        );

        let broken = &json["materials"][1];
        let pbr = &broken["pbrMetallicRoughness"];
        assert_eq!(
            pbr["baseColorFactor"],
            serde_json::json!([1.0, 1.0, 1.0, 1.0])
        );
        assert!((pbr["roughnessFactor"].as_f64().unwrap() - 0.8).abs() < 1e-6);
        assert_eq!(pbr["metallicFactor"], 0.0);
        assert_eq!(broken["alphaCutoff"], 0.5);
        assert!(broken.get("emissiveFactor").is_none());
        assert!(broken.get("extensions").is_none());

        let mut negative = IrMaterial::new("NegativeCutoff");
        negative.blend_mode = BlendMode::Masked;
        negative.alpha_cutoff = -0.25;
        let mut neg_closure = two_slot_closure();
        neg_closure.materials = vec![Some(negative), None];
        neg_closure.textures = vec![None, None];
        let neg_doc = export_closure(&neg_closure, "char.bin", "textures").expect("export closure");
        let neg_json: serde_json::Value = serde_json::from_str(&neg_doc.json).unwrap();
        assert_eq!(neg_json["materials"][0]["alphaCutoff"], 0.0);
    }

    #[test]
    fn out_of_range_lights_fold_hdr_into_intensity() {
        use crate::ir::{IrLight, IrLightKind};

        let light = |color, intensity, radius, location| IrLight {
            name: "Light".into(),
            class: "PointLight".into(),
            kind: IrLightKind::Point,
            location,
            rotation: [0; 3],
            color,
            intensity,
            radius,
            inner_cone_deg: 0.0,
            outer_cone_deg: 0.0,
            lower_color: None,
            lower_brightness: None,
        };
        let level = IrLevel {
            meters_per_uu: 2.0,
            lights: vec![
                light([4.0, 2.0, -1.0], 3.0, 10.0, [0.0; 3]),
                light(
                    [f32::NAN, f32::INFINITY, 0.5],
                    f32::NAN,
                    f32::MAX,
                    [f32::NAN, f32::INFINITY, f32::NEG_INFINITY],
                ),
                light([2.0, 2.0, 2.0], f32::MAX, 0.0, [0.0; 3]),
                light([0.5, 0.25, 0.0], -5.0, 0.0, [0.0; 3]),
            ],
            ..Default::default()
        };
        let doc =
            export_level_with_scale(&level, "m.bin", "tex", ExportScaleMode::Physical).unwrap();
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        let lights = &json["extensions"]["KHR_lights_punctual"]["lights"];

        assert_eq!(lights[0]["color"], serde_json::json!([1.0, 0.5, 0.0]));
        assert_eq!(lights[0]["intensity"], 12.0);
        assert_eq!(lights[0]["range"], 20.0);
        assert_eq!(lights[1]["color"], serde_json::json!([1.0, 1.0, 0.5]));
        assert_eq!(lights[1]["intensity"], 1.0);
        assert!(lights[1].get("range").is_none());
        let bad_node = &json["nodes"][2];
        assert_eq!(bad_node["translation"], serde_json::json!([0.0, 0.0, 0.0]));
        assert_eq!(lights[2]["color"], serde_json::json!([1.0, 1.0, 1.0]));
        assert_eq!(lights[2]["intensity"].as_f64().unwrap() as f32, f32::MAX);
        assert_eq!(lights[3]["color"], serde_json::json!([0.5, 0.25, 0.0]));
        assert_eq!(lights[3]["intensity"], 0.0);

        // Scaled range underflow to 0.0 must also be omitted.
        let underflow_level = IrLevel {
            meters_per_uu: 0.01,
            lights: vec![light([1.0, 1.0, 1.0], 1.0, f32::from_bits(1), [0.0; 3])],
            ..Default::default()
        };
        let underflow_doc =
            export_level_with_scale(&underflow_level, "m.bin", "tex", ExportScaleMode::Physical)
                .unwrap();
        let underflow_json: serde_json::Value = serde_json::from_str(&underflow_doc.json).unwrap();
        assert!(
            underflow_json["extensions"]["KHR_lights_punctual"]["lights"][0]
                .get("range")
                .is_none()
        );
    }

    #[test]
    fn meshes_carry_no_vertex_colour_attribute() {
        let doc = export_mesh(&two_slot_character().mesh, "quad.bin").unwrap();
        assert!(!doc.json.contains("COLOR_0"));
    }

    #[test]
    fn export_mesh_with_materials_writes_slots_and_textures() {
        let mut mesh = two_slot_character().mesh;
        mesh.name = "StaticProp".into();
        let mut mask_mat = IrMaterial::new("LeafMask");
        mask_mat.base_color_tint = [0.5, 0.75, 1.0, 1.0];
        mask_mat.blend_mode = BlendMode::Masked;
        mask_mat.alpha_cutoff = 0.35;
        mask_mat.two_sided = true;

        let mut glow_mat = IrMaterial::new("UnlitGlow");
        glow_mat.unlit = true;

        let slot_materials = [Some(mask_mat), Some(glow_mat)];
        let slot_textures = [
            Some(one_pixel_texture("LeafTex")),
            Some(one_pixel_texture("GlowTex")),
        ];
        let doc = export_mesh_with_materials(
            &mesh,
            &slot_materials,
            &slot_textures,
            &[],
            &[],
            "prop.bin",
            "textures",
        )
        .expect("export mesh with materials");
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        let mats = json["materials"].as_array().unwrap();
        assert_eq!(mats.len(), 2);
        assert_eq!(
            mats[0]["pbrMetallicRoughness"]["baseColorFactor"],
            serde_json::json!([0.5, 0.75, 1.0, 1.0])
        );
        assert_eq!(mats[0]["alphaMode"], "MASK");
        assert!((mats[0]["alphaCutoff"].as_f64().unwrap() - 0.35).abs() < 1e-6);
        assert_eq!(mats[0]["doubleSided"], true);
        assert_eq!(
            mats[1]["emissiveFactor"],
            serde_json::json!([1.0, 1.0, 1.0])
        );
        assert!(mats[1]["emissiveTexture"]["index"].is_number());

        let expected_files: Vec<String> = TextureFileAllocator::new()
            .alloc_slot_maps(slot_materials.len(), &slot_textures, &[], &[])
            .into_iter()
            .map(|(f, _)| format!("textures/{f}"))
            .collect();
        for img in json["images"].as_array().unwrap() {
            let uri = img["uri"].as_str().unwrap();
            assert!(
                expected_files.iter().any(|f| f == uri),
                "{uri} not in {expected_files:?}"
            );
        }
    }

    #[test]
    fn unlit_level_without_glow_pixels_uses_base_instead_of_mask_tint() {
        let mut sign = IrMaterial::new("Sign");
        sign.unlit = true;
        sign.blend_mode = BlendMode::Masked;
        sign.base_color_tint = [0.5, 1.0, 0.25, 0.75];
        sign.emissive_map = Some("MissingGlow".into());
        sign.emissive_color = [8.0, 0.0, 0.0, 1.0];
        // A failed UE4/5 decode clears both the map name and its multiplier.
        let mut cleared = sign.clone();
        cleared.emissive_map = None;
        cleared.emissive_color[..3].fill(0.0);
        let doc = export_level(
            "Signs",
            &[two_slot_character().mesh],
            &[],
            &[],
            &[Some(sign), Some(cleared)],
            &[
                Some(one_pixel_texture("Panel")),
                Some(one_pixel_texture("Other")),
            ],
            &[],
            "signs.bin",
            "tex",
        )
        .unwrap();
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        for slot in 0..2 {
            let mat = &json["materials"][slot];
            let base = &mat["pbrMetallicRoughness"]["baseColorTexture"]["index"];
            assert!(base.is_number());
            assert_eq!(mat["alphaMode"], "MASK");
            assert_eq!(
                mat["pbrMetallicRoughness"]["baseColorFactor"],
                serde_json::json!([0.0, 0.0, 0.0, 0.75])
            );
            assert_eq!(mat["pbrMetallicRoughness"]["metallicFactor"], 1.0);
            assert_eq!(mat["emissiveTexture"]["index"], *base);
            assert_eq!(mat["emissiveFactor"], serde_json::json!([0.5, 1.0, 0.25]));
            assert!(mat.get("extensions").is_none());
        }
    }

    #[test]
    fn single_image_unlit_export_preserves_hdr_and_overrides_packed_metallic() {
        let mut sign = IrMaterial::new("Sign");
        sign.unlit = true;
        sign.blend_mode = BlendMode::Masked;
        sign.base_color_tint = [0.5, 2.0, 0.25, 0.75];
        sign.metallic = 0.25;
        let doc = export_mesh_with_pbr_maps(
            &two_slot_character().mesh,
            &[Some(sign)],
            &[Some(one_pixel_texture("Sign"))],
            &[],
            &[],
            &[Some(one_pixel_texture("Packed"))],
            "sign.bin",
            "tex",
        )
        .unwrap();
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        let mat = &json["materials"][0];
        let pbr = &mat["pbrMetallicRoughness"];
        assert_eq!(
            pbr["baseColorFactor"],
            serde_json::json!([0.0, 0.0, 0.0, 0.75])
        );
        assert_eq!(pbr["metallicFactor"], 1.0);
        assert!(pbr.get("metallicRoughnessTexture").is_none());
        assert_eq!(pbr["baseColorTexture"], mat["emissiveTexture"]);
        assert_eq!(mat["emissiveFactor"], serde_json::json!([0.25, 1.0, 0.125]));
        assert_eq!(
            mat["extensions"]["KHR_materials_emissive_strength"]["emissiveStrength"],
            2.0
        );
        assert_eq!(mat["alphaMode"], "MASK");
        assert_eq!(
            mat["extras"]["unrealizerUnlit"],
            serde_json::json!({
                "baseRgb": [0.5, 2.0, 0.25],
                "glowRgb": [0.0, 0.0, 0.0],
                "glowTexture": null,
                "metallicFactor": 0.25,
                "metalRoughTexture": 1,
                "exportedEmission": {
                    "texture": 0,
                    "factor": [0.25, 1.0, 0.125],
                    "strength": 2.0
                }
            })
        );
    }

    #[test]
    fn composed_unlit_strength_uses_the_visible_pixel_peak() {
        let mut base = IrTexture::new("White");
        base.push_mip(IrTextureMip::new(1, 1, vec![255; 4]).unwrap())
            .unwrap();
        let mut glow = IrTexture::new("Black");
        glow.push_mip(IrTextureMip::new(1, 1, vec![0, 0, 0, 255]).unwrap())
            .unwrap();
        let (png, strength) =
            compose_unlit_png(Some(&base), &glow, [1.0; 3], [10000.0; 3], true).unwrap();
        assert_eq!(strength, 1.0);
        assert_eq!(
            crate::export::png::decode_png_rgba(&png).unwrap(),
            (1, 1, vec![255; 4])
        );
    }

    #[test]
    fn composed_unlit_downsamples_nearest_sources_in_linear_colour() {
        let mut base = IrTexture::new("Stripes");
        base.push_mip(
            IrTextureMip::new(8192, 1, [255, 255, 255, 255, 0, 0, 0, 255].repeat(4096)).unwrap(),
        )
        .unwrap();
        let mut glow = IrTexture::new("Black");
        glow.push_mip(IrTextureMip::new(1, 1, vec![0, 0, 0, 255]).unwrap())
            .unwrap();
        let (png, strength) =
            compose_unlit_png(Some(&base), &glow, [1.0; 3], [1.0; 3], true).unwrap();
        assert_eq!(strength, 1.0);
        assert_eq!(
            crate::export::png::decode_png_rgba(&png).unwrap(),
            (4096, 1, [188, 188, 188, 255].repeat(4096))
        );
    }

    #[test]
    fn level_glow_uses_the_correct_image_even_when_names_match() {
        let mut mat = IrMaterial::new("Sign");
        mat.unlit = true;
        mat.blend_mode = BlendMode::Masked;
        mat.base_color_tint = [0.0, 0.0, 0.5, 0.75];
        mat.emissive_map = Some("Panel".into());
        mat.emissive_color = [2.0, 0.0, 0.0, 1.0];
        let mut base = IrTexture::new("Panel");
        base.push_mip(IrTextureMip::new(1, 1, vec![0, 0, 255, 127]).unwrap())
            .unwrap();
        let mut glow = IrTexture::new("Panel");
        glow.push_mip(IrTextureMip::new(2, 1, vec![0, 0, 0, 255, 255, 0, 0, 255]).unwrap())
            .unwrap();
        let doc = export_resolved_level_with_maps(
            "Sign",
            &[two_slot_character().mesh],
            &[],
            &[],
            &[],
            &[Some(mat)],
            &[Some(base)],
            &[],
            &[Some(glow)],
            "sign.bin",
            "tex",
            0.01,
            ExportScaleMode::Physical,
        )
        .unwrap();
        let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
        let mat = &json["materials"][0];
        let pbr = &mat["pbrMetallicRoughness"];
        assert_eq!(pbr["baseColorTexture"]["index"], 0);
        assert_eq!(
            pbr["baseColorFactor"],
            serde_json::json!([0.0, 0.0, 0.0, 0.75])
        );
        assert_eq!(pbr["metallicFactor"], 1.0);
        assert_eq!(mat["alphaMode"], "MASK");
        assert_eq!(mat["extras"]["unrealizerUnlit"]["glowTexture"], 1);
        assert_eq!(
            mat["extras"]["unrealizerUnlit"]["glowRgb"],
            serde_json::json!([2.0, 0.0, 0.0])
        );
        assert_eq!(mat["emissiveTexture"]["index"], 2);
        assert_eq!(
            mat["extensions"]["KHR_materials_emissive_strength"]["emissiveStrength"],
            2.0
        );
        assert_eq!(json["images"][1]["uri"], "tex/Panel_1.png");
        assert_eq!(json["images"][2]["mimeType"], "image/png");
        let view = json["images"][2]["bufferView"].as_u64().unwrap() as usize;
        let view = &json["bufferViews"][view];
        let offset = view["byteOffset"].as_u64().unwrap() as usize;
        let len = view["byteLength"].as_u64().unwrap() as usize;
        assert_eq!(
            crate::export::png::decode_png_rgba(&doc.bin[offset..][..len]).unwrap(),
            (2, 1, vec![0, 0, 137, 255, 255, 0, 137, 255])
        );
    }

    #[test]
    fn sanitize_file_stem_blocks_traversal_windows_illegal_and_dos_names() {
        assert_eq!(
            sanitize_file_stem("../../etc/passwd", "x"),
            "____etc_passwd"
        );
        assert_eq!(sanitize_file_stem(r"C:\evil\name", "x"), "C__evil_name");
        assert_eq!(sanitize_file_stem("a<b>c*d?e|f\"", "x"), "a_b_c_d_e_f_");
        assert_eq!(sanitize_file_stem("CON", "x"), "_CON");
        assert_eq!(sanitize_file_stem("nul.txt", "x"), "_nul.txt");
        assert_eq!(sanitize_file_stem("COM1", "x"), "_COM1");
        assert_eq!(sanitize_file_stem("lpt9", "x"), "_lpt9");
        assert_eq!(windows_safe_stem("Rock..1.."), "Rock..1");
        assert_eq!(windows_safe_stem("Con.01"), "_Con.01");
        assert_eq!(windows_safe_stem("Console"), "Console");
        assert_eq!(sanitize_file_stem("...", "fallback"), "_");
        assert_eq!(sanitize_file_stem(".", "fallback"), "fallback");
    }

    #[test]
    fn multi_root_standard_ir_matches_ir_skeleton_global_bind_matrices_and_gltf_ibm() {
        use crate::ir::{IrBone, IrVertex};

        let mut mesh = IrSkeletalMesh::new("MultiRoot");
        // Bone 0: primary root rotated +90 deg about Unreal Z.
        let mut root0 = IrBone::new("Root0", -1);
        root0.bind_translation = [100.0, 0.0, 0.0];
        root0.bind_rotation = [
            0.0,
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
        ];
        mesh.skeleton.add_bone(root0);

        // Bone 1: child of Root0 translated +50 along local X -> world (100, 50, 0).
        let mut child = IrBone::new("Child", 0);
        child.bind_translation = [50.0, 0.0, 0.0];
        child.bind_rotation = [
            0.0,
            0.0,
            -std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
        ];
        mesh.skeleton.add_bone(child);

        // Bone 2: second independent root (parent = -1) rotated +90 deg about Unreal X.
        let mut root2 = IrBone::new("Root2", -1);
        root2.bind_translation = [0.0, 200.0, 50.0];
        root2.bind_rotation = [
            std::f32::consts::FRAC_1_SQRT_2,
            0.0,
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
        ];
        mesh.skeleton.add_bone(root2);

        mesh.add_vertex(IrVertex::new([100.0, 50.0, 0.0], [0.0, 0.0]));
        mesh.add_vertex(IrVertex::new([101.0, 50.0, 0.0], [1.0, 0.0]));
        mesh.add_vertex(IrVertex::new([100.0, 51.0, 0.0], [0.0, 1.0]));
        mesh.indices = vec![0, 1, 2];

        // 1. IrSkeleton::global_bind_matrices() (Standard IR) must place Child at (100, 50, 0)
        //    and Root2 at (0, 200, 50) with no i == 0 conjugation hack.
        let ir_globals = mesh.skeleton.global_bind_matrices();
        assert!(
            (ir_globals[1][12] - 100.0).abs() < 1e-4,
            "{:?}",
            &ir_globals[1][12..15]
        );
        assert!(
            (ir_globals[1][13] - 50.0).abs() < 1e-4,
            "{:?}",
            &ir_globals[1][12..15]
        );
        assert!(
            (ir_globals[1][14] - 0.0).abs() < 1e-4,
            "{:?}",
            &ir_globals[1][12..15]
        );
        assert!(
            (ir_globals[2][12] - 0.0).abs() < 1e-4,
            "{:?}",
            &ir_globals[2][12..15]
        );
        assert!(
            (ir_globals[2][13] - 200.0).abs() < 1e-4,
            "{:?}",
            &ir_globals[2][12..15]
        );
        assert!(
            (ir_globals[2][14] - 50.0).abs() < 1e-4,
            "{:?}",
            &ir_globals[2][12..15]
        );

        // 2. glTF InverseBindMatrices must invert each bone's exact transformed world bind position.
        let mut ch = IrCharacter::new("MultiRoot");
        ch.skeleton = mesh.skeleton.clone();
        ch.mesh = mesh;
        let out = export_character(&ch, "multi_root.bin").unwrap();
        let json: serde_json::Value = serde_json::from_str(&out.json).unwrap();
        let ibm_acc = json["skins"][0]["inverseBindMatrices"].as_u64().unwrap() as usize;
        let bv = json["accessors"][ibm_acc]["bufferView"].as_u64().unwrap() as usize;
        let byte_off = json["bufferViews"][bv]["byteOffset"].as_u64().unwrap_or(0) as usize
            + json["accessors"][ibm_acc]["byteOffset"]
                .as_u64()
                .unwrap_or(0) as usize;
        let count = json["accessors"][ibm_acc]["count"].as_u64().unwrap() as usize;
        assert_eq!(count, 3);
        let ibms: Vec<f32> = out.bin[byte_off..byte_off + count * 16 * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| f32::from_le_bytes(c))
            .collect();
        for (i, g) in ir_globals.iter().enumerate() {
            let p_gltf = transform_position([g[12], g[13], g[14]], METERS_PER_UU_UE45);
            let m = &ibms[i * 16..(i + 1) * 16];
            // Applying IBM * p_gltf (homogeneous w=1) must map the bone's world bind origin to (0, 0, 0).
            let ox = m[0] * p_gltf[0] + m[4] * p_gltf[1] + m[8] * p_gltf[2] + m[12];
            let oy = m[1] * p_gltf[0] + m[5] * p_gltf[1] + m[9] * p_gltf[2] + m[13];
            let oz = m[2] * p_gltf[0] + m[6] * p_gltf[1] + m[10] * p_gltf[2] + m[14];
            assert!(
                ox.abs() < 1e-5 && oy.abs() < 1e-5 && oz.abs() < 1e-5,
                "bone {i} IBM * bind_pos = ({ox}, {oy}, {oz})"
            );
        }
    }

    #[test]
    fn no_smooth_material_uses_nearest_sampler_without_affecting_linear_peer() {
        let mut closure = two_slot_closure();
        let tex = one_pixel_texture("SharedSkin");
        let glow = one_pixel_texture("CrispGlow");
        let smooth_mat = IrMaterial::new("Smooth");
        let mut crisp_mat = IrMaterial::new("Crisp");
        crisp_mat.no_smooth = true;
        crisp_mat.emissive_map = Some("CrispGlow".into());
        closure.materials = vec![Some(smooth_mat), Some(crisp_mat)];
        closure.textures = vec![Some(tex.clone()), Some(tex)];
        closure.emissive_textures = vec![None, Some(glow)];

        let out = export_closure(&closure, "sampler.bin", "textures").unwrap();
        let json: serde_json::Value = serde_json::from_str(&out.json).unwrap();
        let samplers = json["samplers"].as_array().unwrap();
        let textures = json["textures"].as_array().unwrap();
        let mats = json["materials"].as_array().unwrap();

        let smooth_tex = mats[0]["pbrMetallicRoughness"]["baseColorTexture"]["index"]
            .as_u64()
            .unwrap() as usize;
        let crisp_tex = mats[1]["pbrMetallicRoughness"]["baseColorTexture"]["index"]
            .as_u64()
            .unwrap() as usize;
        let crisp_glow = mats[1]["emissiveTexture"]["index"].as_u64().unwrap() as usize;
        assert_ne!(smooth_tex, crisp_tex);
        assert_eq!(
            textures[smooth_tex]["source"],
            textures[crisp_tex]["source"]
        );

        let smooth_sampler = textures[smooth_tex]["sampler"].as_u64().unwrap() as usize;
        let crisp_sampler = textures[crisp_tex]["sampler"].as_u64().unwrap() as usize;
        let glow_sampler = textures[crisp_glow]["sampler"].as_u64().unwrap() as usize;
        assert_eq!(samplers[smooth_sampler]["magFilter"].as_u64(), Some(9729));
        assert_eq!(samplers[crisp_sampler]["magFilter"].as_u64(), Some(9728));
        assert_eq!(samplers[crisp_sampler]["minFilter"].as_u64(), Some(9987));
        assert_eq!(glow_sampler, crisp_sampler);
    }
}
