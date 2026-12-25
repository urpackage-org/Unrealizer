// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE2 `USkeletalMesh` deserialization (UEViewer `UnMesh2.h` /
//! `UnMesh2.cpp`): float positions and UVs, `FVertInfluence` skinning, and the
//! embedded reference skeleton. Geometry is built from the base mesh (the path
//! UEViewer's `ConvertBaseMesh` uses). Packages whose base mesh TLazyArrays
//! were stripped fall back to LOD 0's render data (skinning stream + rigid
//! vertex stream), decoded the way the engine's renderer reads it.
//!
//! UE2 stores the mesh already flipped from ActorX's axes (UE1 does not), and
//! `VTriangle` indices are used in stored order (no wedge swap), so data enters
//! IR as-is.

use std::collections::HashMap;

use crate::assets::common::{export_reader, PkgReader};
use crate::error::{ParseError, Result};
use crate::ir::{
    IrBone, IrInfluence, IrMeshMaterial, IrMeshSection, IrSkeletalMesh, IrSkeleton, IrVertex,
};
use crate::package::primitives::FVector;
use crate::package::{ExportEntry, Package};

use super::{
    ensure_count, read_fbox, read_fname_text, read_fsphere, read_lazy_count, read_object_ref,
    skip_fixed, skip_property_list,
};

/// `FMeshWedge` (UE2): a vertex reference with float UVs.
struct RawWedge {
    i_vertex: u32,
    u: f32,
    v: f32,
}

/// `VTriangle`: three wedge indices + material slots + smoothing groups.
struct RawTriangle {
    wedge_index: [u32; 3],
    mat_index: u8,
    _aux_mat_index: u8,
    _smoothing_groups: u32,
}

/// `FVertInfluence`: one (weight, point, bone) influence.
struct RawInfluence {
    weight: f32,
    point_index: u32,
    bone_index: u16,
}

/// `FSkelMeshSection` fields used to rebuild faces from LOD render data
/// (engine order: MaterialIndex, FirstIndex, MinIndex, MaxIndex, TotalVerts,
/// MaxInfluences, ShaderIndex, FirstFace, TotalFaces).
struct RawSection {
    material_index: u16,
    first_index: u16,
    /// `MaxInfluences`, reused by rigid sections as the bone index.
    bone_index: u16,
    first_face: u16,
    num_faces: u16,
}

/// Render data of LOD 0, used when the base mesh TLazyArrays are empty.
#[derive(Default)]
struct LodRenderData {
    skinning: Vec<u32>,
    skin_points: Vec<FVector>,
    smooth_sections: Vec<RawSection>,
    rigid_sections: Vec<RawSection>,
    smooth_indices: Vec<u16>,
    rigid_indices: Vec<u16>,
    /// `FAnimMeshVertex` position and UV (reference pose, mesh space).
    rigid_verts: Vec<([f32; 3], [f32; 2])>,
}

/// `FMeshMaterial`: poly flags + texture index (same as UE1).
struct RawMaterial {
    poly_flags: u32,
    texture_index: i32,
}

struct SkeletalHeader<'a> {
    r: PkgReader<'a>,
    version: i32,
    textures: Vec<i32>,
    placement: crate::ir::mesh::LegacyMeshPlacement,
    /// `ULodMesh` faces and wedges: the geometry of the legacy layout
    /// (`Version < 2`), unused render leftovers after that.
    lod_faces: Vec<RawTriangle>,
    lod_wedges: Vec<RawWedge>,
}

fn read_skeletal_mesh_header<'a>(
    pkg: &'a Package,
    export: &ExportEntry,
    data: &'a [u8],
) -> Result<SkeletalHeader<'a>> {
    let mut r = export_reader(pkg, export, data)?;
    skip_property_list(&mut r, pkg)?;
    let _bounding_box = read_fbox(&mut r)?;
    let _bounding_sphere = read_fsphere(&mut r)?;

    let version = r.read_i32()?;
    let _vertex_count = r.read_i32()?;
    let verts = r.read_array_count()?; // TArray<FMeshVert>
    skip_fixed(&mut r, verts, 4)?;
    if version < 2 {
        // Legacy dummy `TArray<FMeshTri>` (3 verts, 3 byte UVs, flags, texture).
        let tris = r.read_array_count()?;
        skip_fixed(&mut r, tris, 20)?;
    }
    let textures = read_object_ref_array(&mut r)?;
    let mesh_scale = r.read_fvector()?;
    let mesh_origin = r.read_fvector()?;
    let rot_origin = r.read_frotator()?;
    let placement = crate::ir::mesh::LegacyMeshPlacement {
        origin: [mesh_origin.x, mesh_origin.y, mesh_origin.z],
        rotation: [rot_origin.pitch, rot_origin.yaw, rot_origin.roll],
        scale: [mesh_scale.x, mesh_scale.y, mesh_scale.z],
    };
    if version < 2 {
        let _collapse_point_thus = read_u16_array(&mut r)?;
    }
    let _face_level = read_u16_array(&mut r)?;
    let lod_faces = read_lod_faces(&mut r)?;
    let _collapse_wedge_thus = read_u16_array(&mut r)?;
    let lod_wedges = read_lod_wedges(&mut r)?;
    Ok(SkeletalHeader {
        r,
        version,
        textures,
        placement,
        lod_faces,
        lod_wedges,
    })
}

/// Parse a UE2 `USkeletalMesh` export into IR, returning the mesh and the
/// package index of its referenced `UMeshAnimation` (0 = none).
pub(super) fn parse_skeletal_mesh(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Result<(IrSkeletalMesh, i32)> {
    parse_skeletal_mesh_with(pkg, export, data, false)
}

/// `force_lod_geometry` builds from LOD 0 render data even when the base mesh
/// is present (tests compare both paths on stock meshes).
fn parse_skeletal_mesh_with(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    force_lod_geometry: bool,
) -> Result<(IrSkeletalMesh, i32)> {
    let SkeletalHeader {
        mut r,
        version,
        textures,
        placement,
        lod_faces,
        lod_wedges,
    } = read_skeletal_mesh_header(pkg, export, data)?;
    let materials = read_materials(&mut r)?;
    let _mesh_scale_max = r.read_f32()?;
    let _lod_hysteresis = r.read_f32()?;
    let _lod_strength = r.read_f32()?;
    let _lod_min_verts = r.read_i32()?;
    let _lod_morph = r.read_f32()?;
    let _lod_z_displace = r.read_f32()?;
    if version >= 3 {
        // Impostor fields.
        let _has_impostor = r.read_i32()?;
        let _sprite_material = read_object_ref(&mut r)?;
        let _imp_location = r.read_fvector()?;
        let _imp_rotation = r.read_frotator()?;
        let _imp_scale = r.read_fvector()?;
        let _imp_color = r.read_fcolor()?;
        let _imp_space_mode = r.read_i32()?;
        let _imp_draw_mode = r.read_i32()?;
        let _imp_light_mode = r.read_i32()?;
    }
    if version >= 4 {
        let _skin_tesselation_factor = r.read_f32()?;
    }

    // USkeletalMesh fields.
    let points2 = read_fvector_array(&mut r)?; // TArray<FVector> (Version 1 only)
    let skeleton = read_ref_skeleton(&mut r, pkg)?;
    let animation_ref = read_object_ref(&mut r)?;
    let _skeletal_depth = r.read_i32()?;
    let multi_blends = read_weight_indices(&mut r)?;
    let weights = read_legacy_bone_influences(&mut r)?;
    let _attach_aliases = read_fname_array(&mut r, pkg)?;
    let _attach_bone_names = read_fname_array(&mut r, pkg)?;
    let attach_coords = r.read_array_count()?;
    skip_fixed(&mut r, attach_coords, 48)?; // FCoords = 4 * FVector

    let mut mesh = if version < 2 {
        // Legacy layout (UE2 package v106, mesh Version 1): no LOD
        // models or raw TLazyArrays. Dummy smooth/static `FLODMeshSection`
        // arrays and a collapse remap close the mesh, and the geometry is
        // Points + ULodMesh Wedges/Faces + the legacy weights (the engine's
        // `USkeletalMesh::ReconstructRawMesh`).
        let _smooth_sections = read_sections(&mut r)?;
        let _static_sections = read_sections(&mut r)?;
        let _collapse_remap = read_u16_array(&mut r)?;
        let influences = legacy_influences(&multi_blends, &weights, skeleton.bones.len());
        build_mesh(
            export, skeleton, points2, lod_wedges, lod_faces, influences, materials, textures,
        )
    } else {
        // UC2 (UE2X) adds one int before the LOD models from version 136.
        if r.pkg().header.uses_int32_indices() && r.version >= 136 {
            let _f338 = r.read_i32()?;
        }
        // Modern layout: LODModels, then the base mesh TLazyArrays.
        let lod0 = read_lod_models(&mut r)?;
        let _f224 = read_object_ref(&mut r)?;
        let mut points = read_fvector_tlazy(&mut r)?;
        let mut wedges = read_wedges_tlazy(&mut r)?;
        let mut triangles = read_triangles_tlazy(&mut r)?;
        let mut influences = read_influences_tlazy(&mut r)?;
        let _collapse_wedge = read_u16_tlazy(&mut r)?;
        let _f1c8 = read_u16_tlazy(&mut r)?;

        (points, wedges, triangles, influences) = pick_geometry(
            (points, wedges, triangles, influences),
            lod0.as_ref(),
            force_lod_geometry,
        );

        build_mesh(
            export, skeleton, points, wedges, triangles, influences, materials, textures,
        )
    }?;

    // Deferred collision/physics tail (AuthKey, KarmaProps, BoundingSpheres,
    // BoundingBoxes, f32C, CollisionMesh and game-specific extras). These are
    // the last fields in the export, so skip to the end (UEViewer drops them
    // for unknown games the same way).
    if r.version >= 120 {
        let _auth_key = r.read_u32()?;
    }
    skip_to_export_end(&mut r)?;

    mesh.legacy_placement = Some(placement);
    Ok((mesh, animation_ref))
}

// ---------------------------------------------------------------------------
// Array readers
// ---------------------------------------------------------------------------

fn read_object_ref_array(r: &mut PkgReader<'_>) -> Result<Vec<i32>> {
    let count = ensure_count(r.read_array_count()?, "textures")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(read_object_ref(r)?);
    }
    Ok(out)
}

fn read_u16_array(r: &mut PkgReader<'_>) -> Result<Vec<u16>> {
    let count = ensure_count(r.read_array_count()?, "u16 array")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(r.read_u16()?);
    }
    Ok(out)
}

fn read_fvector_array(r: &mut PkgReader<'_>) -> Result<Vec<FVector>> {
    let count = ensure_count(r.read_array_count()?, "points")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(r.read_fvector()?);
    }
    Ok(out)
}

fn read_fname_array(r: &mut PkgReader<'_>, pkg: &Package) -> Result<Vec<String>> {
    let count = ensure_count(r.read_array_count()?, "names")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(read_fname_text(r, pkg)?);
    }
    Ok(out)
}

fn read_fvector_tlazy(r: &mut PkgReader<'_>) -> Result<Vec<FVector>> {
    let count = ensure_count(read_lazy_count(r)?, "points")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(r.read_fvector()?);
    }
    Ok(out)
}

fn read_wedges_tlazy(r: &mut PkgReader<'_>) -> Result<Vec<RawWedge>> {
    let count = ensure_count(read_lazy_count(r)?, "wedges")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(RawWedge {
            i_vertex: r.read_u16()? as u32,
            u: r.read_f32()?,
            v: r.read_f32()?,
        });
    }
    Ok(out)
}

fn read_triangles_tlazy(r: &mut PkgReader<'_>) -> Result<Vec<RawTriangle>> {
    let count = ensure_count(read_lazy_count(r)?, "triangles")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(RawTriangle {
            wedge_index: [
                r.read_u16()? as u32,
                r.read_u16()? as u32,
                r.read_u16()? as u32,
            ],
            mat_index: r.read_u8()?,
            _aux_mat_index: r.read_u8()?,
            _smoothing_groups: r.read_u32()?,
        });
    }
    Ok(out)
}

fn read_influences_tlazy(r: &mut PkgReader<'_>) -> Result<Vec<RawInfluence>> {
    let count = ensure_count(read_lazy_count(r)?, "influences")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(RawInfluence {
            weight: r.read_f32()?,
            point_index: r.read_u16()? as u32,
            bone_index: r.read_u16()?,
        });
    }
    Ok(out)
}

/// `TArray<FMeshFace>` (`ULodMesh`): three wedge indices and a material slot.
fn read_lod_faces(r: &mut PkgReader<'_>) -> Result<Vec<RawTriangle>> {
    let count = ensure_count(r.read_array_count()?, "LOD faces")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(RawTriangle {
            wedge_index: [
                r.read_u16()? as u32,
                r.read_u16()? as u32,
                r.read_u16()? as u32,
            ],
            mat_index: r.read_u16()? as u8,
            _aux_mat_index: 0,
            _smoothing_groups: 1,
        });
    }
    Ok(out)
}

/// `TArray<FMeshWedge>` (`ULodMesh`): same record as the raw wedges.
fn read_lod_wedges(r: &mut PkgReader<'_>) -> Result<Vec<RawWedge>> {
    let count = ensure_count(r.read_array_count()?, "LOD wedges")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(RawWedge {
            i_vertex: r.read_u16()? as u32,
            u: r.read_f32()?,
            v: r.read_f32()?,
        });
    }
    Ok(out)
}

fn read_u16_tlazy(r: &mut PkgReader<'_>) -> Result<Vec<u16>> {
    let count = ensure_count(read_lazy_count(r)?, "u16 array")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(r.read_u16()?);
    }
    Ok(out)
}

/// Per-material slot offset record: `(file_offset_of_texture_index, poly_flags, texture_index)`.
pub(super) type MaterialOffsets = Vec<(usize, u32, i32)>;

/// Locate the `FMeshMaterial.TextureIndex` byte offsets inside a UE2
/// `SkeletalMesh` (`(texture_count, MaterialOffsets)`), used to patch
/// `ucc make`'s zeroed `FMeshMaterial.TextureIndex` values back to `0..N-1`.
pub(super) fn skeletal_mesh_material_offsets(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Result<(usize, MaterialOffsets)> {
    let SkeletalHeader {
        mut r, textures, ..
    } = read_skeletal_mesh_header(pkg, export, data)?;

    let base = export.serial_offset.max(0) as usize;
    let count = ensure_count(r.read_array_count()?, "materials")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let poly_flags = r.read_u32()?;
        let tex_idx_offset = base + r.position() as usize;
        let texture_index = r.read_i32()?;
        out.push((tex_idx_offset, poly_flags, texture_index));
    }
    Ok((textures.len(), out))
}

fn read_materials(r: &mut PkgReader<'_>) -> Result<Vec<RawMaterial>> {
    let count = ensure_count(r.read_array_count()?, "materials")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(RawMaterial {
            poly_flags: r.read_u32()?,
            texture_index: r.read_i32()?,
        });
    }
    Ok(out)
}

/// `VWeightIndex`: legacy per-influence-count vertex grouping (usually
/// empty): entry `m` lists the points with `m + 1` influences and where their
/// run starts in the bone influences.
fn read_weight_indices(r: &mut PkgReader<'_>) -> Result<Vec<(Vec<u16>, i32)>> {
    let count = ensure_count(r.read_array_count()?, "weight indices")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let points = read_u16_array(r)?;
        let start_bone_inf = r.read_i32()?;
        out.push((points, start_bone_inf));
    }
    Ok(out)
}

/// `VBoneInfluence`: legacy (weight, bone) pairs (usually empty).
fn read_legacy_bone_influences(r: &mut PkgReader<'_>) -> Result<Vec<(u16, u16)>> {
    let count = ensure_count(r.read_array_count()?, "bone influences")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push((r.read_u16()?, r.read_u16()?)); // BoneWeight, BoneIndex
    }
    Ok(out)
}

/// Unwind the legacy weights into per-point influences, as the engine's
/// `USkeletalMesh::ReconstructRawMesh` does: single-influence points weigh
/// 1.0, the rest `BoneWeight / 65535`, and a bone outside the skeleton
/// becomes bone 0 with no weight.
fn legacy_influences(
    multi_blends: &[(Vec<u16>, i32)],
    weights: &[(u16, u16)],
    bone_count: usize,
) -> Vec<RawInfluence> {
    let mut out = Vec::new();
    for (m, (points, start)) in multi_blends.iter().enumerate().take(7) {
        let mut next = (*start).max(0) as usize;
        for &point in points {
            for _ in 0..=m {
                let Some(&(weight, bone_index)) = weights.get(next) else {
                    return out;
                };
                next += 1;
                let weight = if m == 0 { 1.0 } else { weight as f32 / 65535.0 };
                let known = (bone_index as usize) < bone_count;
                out.push(RawInfluence {
                    weight: if known { weight } else { 0.0 },
                    point_index: point as u32,
                    bone_index: if known { bone_index } else { 0 },
                });
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Skeleton and LOD model parsing
// ---------------------------------------------------------------------------

/// `FMeshBone` (UE1-3): name, flags, `VJointPos` (orientation + position +
/// length + size), then NumChildren and ParentIndex. UE2 needs no axis flip.
fn read_ref_skeleton(r: &mut PkgReader<'_>, pkg: &Package) -> Result<IrSkeleton> {
    let count = ensure_count(r.read_array_count()?, "ref skeleton")?;
    let mut skeleton = IrSkeleton::new();
    for i in 0..count {
        let name = read_fname_text(r, pkg)?;
        let _flags = r.read_u32()?;
        let orientation = r.read_fquat()?;
        let position = r.read_fvector()?;
        let _length = r.read_f32()?;
        let _size = r.read_fvector()?;
        let _num_children = r.read_i32()?;
        let parent_index = r.read_i32()?;

        // Bone 0 is the root whatever it stores (itself in shipped files), and
        // a later self-reference is one more root.
        let parent = if i == 0 || parent_index == i as i32 {
            -1
        } else if parent_index >= count as i32 {
            return Err(ParseError::InvalidData {
                offset: r.pos() - 4,
                message: format!(
                    "bone {i} has parent {parent_index} outside the {count}-bone skeleton"
                ),
            });
        } else {
            parent_index
        };
        let mut bone = IrBone::new(name, parent);
        bone.bind_translation = [position.x, position.y, position.z];
        // Undo the stored child conjugation (keyed on bone index i > 0) for Standard IR.
        let q = orientation;
        bone.bind_rotation = if i > 0 {
            [-q.x, -q.y, -q.z, q.w]
        } else {
            [q.x, q.y, q.z, q.w]
        };
        skeleton.add_bone(bone);
    }
    // Each walk marks its own chain and stops at any previously checked chain.
    let mut seen = vec![usize::MAX; count];
    for start in 0..count {
        let mut index = start as i32;
        while let Ok(i) = usize::try_from(index) {
            if seen[i] == start {
                return Err(ParseError::InvalidData {
                    offset: r.pos(),
                    message: format!("parent cycle at bone {i}"),
                });
            }
            if seen[i] != usize::MAX {
                break;
            }
            seen[i] = start;
            index = skeleton.bones[i].parent;
        }
    }
    Ok(skeleton)
}

/// Consume every `FStaticLODModel`, keeping LOD 0's render data (sections,
/// index buffers, skinning stream and rigid vertex stream). The editable
/// TLazyArrays are skipped; the byte layout is parsed exactly so packages with
/// LODs do not misalign the reader.
fn read_lod_models(r: &mut PkgReader<'_>) -> Result<Option<LodRenderData>> {
    let count = ensure_count(r.read_array_count()?, "LOD models")?;
    let mut lod0 = None;
    for _ in 0..count {
        let mut lod = LodRenderData::default();
        let skinning = ensure_count(r.read_array_count()?, "skinning data")?;
        for _ in 0..skinning {
            lod.skinning.push(r.read_u32()?);
        }
        let skin_points = ensure_count(r.read_array_count()?, "skin points")?;
        for _ in 0..skin_points {
            // FSkinPoint = FVector + FMeshNorm(uint32)
            lod.skin_points.push(r.read_fvector()?);
            let _normal = r.read_u32()?;
        }
        let _num_soft_wedges = r.read_i32()?;
        lod.smooth_sections = read_sections(r)?;
        lod.rigid_sections = read_sections(r)?;
        lod.smooth_indices = read_raw_index_buffer(r)?; // SoftIndices
        lod.rigid_indices = read_raw_index_buffer(r)?; // RigidIndices
                                                       // FSkinVertexStream: Revision, f18, f1C, Verts.
        let _revision = r.read_i32()?;
        let _f18 = r.read_i32()?;
        let _f1c = r.read_i32()?;
        let verts = ensure_count(r.read_array_count()?, "rigid verts")?;
        for _ in 0..verts {
            // FAnimMeshVertex = Pos + Norm + UV(float)
            let pos = r.read_fvector()?;
            let _norm = r.read_fvector()?;
            let uv = [r.read_f32()?, r.read_f32()?];
            lod.rigid_verts.push(([pos.x, pos.y, pos.z], uv));
        }
        // TLazyArrays.
        let inf = read_lazy_count(r)?;
        skip_fixed(r, inf, 8)?; // FVertInfluence
        let wedges = read_lazy_count(r)?;
        skip_fixed(r, wedges, 10)?; // FMeshWedge
        let faces = read_lazy_count(r)?;
        skip_fixed(r, faces, 8)?; // FMeshFace
        let points = read_lazy_count(r)?;
        skip_fixed(r, points, 12)?; // FVector
        let _lod_distance_factor = r.read_f32()?;
        let _lod_hysteresis = r.read_f32()?;
        let _num_shared_verts = r.read_i32()?;
        let _lod_max_influences = r.read_i32()?;
        let _f114 = r.read_i32()?;
        let _f118 = r.read_i32()?;
        if r.pkg().header.uses_int32_indices() {
            skip_uc2_lod_tail(r)?;
        }
        if lod0.is_none() {
            lod0 = Some(lod);
        }
    }
    Ok(lod0)
}

/// `TArray<FSkelMeshSection>` (9 * uint16 each).
fn read_sections(r: &mut PkgReader<'_>) -> Result<Vec<RawSection>> {
    let count = ensure_count(r.read_array_count()?, "LOD sections")?;
    let mut out = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        let material_index = r.read_u16()?;
        let first_index = r.read_u16()?;
        let _min_index = r.read_u16()?;
        let _max_index = r.read_u16()?;
        let _total_verts = r.read_u16()?;
        let bone_index = r.read_u16()?;
        let _shader_index = r.read_u16()?;
        let first_face = r.read_u16()?;
        let num_faces = r.read_u16()?;
        out.push(RawSection {
            material_index,
            first_index,
            bone_index,
            first_face,
            num_faces,
        });
    }
    Ok(out)
}

/// UC2 (UE2X) extends `FStaticLODModel` with Xbox render data (UEViewer
/// `UnMesh2.h`, `FUC2Unk1`/`FUC2Unk2`). Licensee 1 packs it into shorts and
/// bytes; licensee 0 stores every component as an int.
fn skip_uc2_lod_tail(r: &mut PkgReader<'_>) -> Result<()> {
    let packed = r.pkg().header.licensee_version == 1;
    if r.version >= 136 {
        skip_fixed(r, 1, 36)?; // three FVectors
    }
    if r.version >= 127 {
        let sections = ensure_count(r.read_array_count()?, "uc2 lod sections")?;
        skip_fixed(r, sections as i32, 18)?; // FSkelMeshSection
        let shorts = ensure_count(r.read_array_count()?, "uc2 lod shorts")?;
        skip_fixed(r, shorts as i32, 2)?;
        let _f_bc = r.read_i32()?;
        skip_fixed(r, 1, 12)?; // f14, f18, f1C
                               // The v150 prototype (licensee 1) stores the count directly, followed
                               // by 30-byte vertices. v151 adds a residency flag before the optional
                               // array and packs vertices into 22 bytes.
        let v150_packed = packed && r.version == 150;
        let in_gpu_memory = packed && !v150_packed && r.read_i32()? != 0;
        if !in_gpu_memory {
            let verts = ensure_count(r.read_array_count()?, "uc2 lod verts")?;
            let stride = if v150_packed {
                30
            } else if packed {
                22
            } else {
                64
            };
            skip_fixed(r, verts as i32, stride)?;
        }
        if r.version >= 128 {
            let groups = ensure_count(r.read_array_count()?, "uc2 lod groups")?;
            for _ in 0..groups {
                let _f0 = r.read_u16()?;
                let n = ensure_count(r.read_array_count()?, "uc2 lod group items")?;
                skip_fixed(r, n as i32, 2)?;
            }
        }
    }
    Ok(())
}

/// `FRawIndexBuffer`: TArray<uint16> + Revision.
fn read_raw_index_buffer(r: &mut PkgReader<'_>) -> Result<Vec<u16>> {
    let indices = read_u16_array(r)?;
    let _revision = r.read_i32()?;
    Ok(indices)
}

/// Base-mesh style geometry: points, wedges, triangles, influences.
type BaseGeometry = (
    Vec<FVector>,
    Vec<RawWedge>,
    Vec<RawTriangle>,
    Vec<RawInfluence>,
);

/// The geometry to build the mesh from. Some shipped packages strip the
/// editable TLazyArrays (base mesh and LOD wedges/faces/influences), so only
/// LOD render data is left. Others (mod meshes such as Bloodworm's WormBaby
/// or Unreal4Ever's Default) keep the base geometry but strip its influences,
/// which leaves a mesh no animation can move: the LOD's weights are used then.
fn pick_geometry(base: BaseGeometry, lod: Option<&LodRenderData>, force_lod: bool) -> BaseGeometry {
    let Some(lod) = lod else {
        return base;
    };
    if base.1.is_empty() || force_lod {
        return lod_render_geometry(lod);
    }
    if base.3.is_empty() {
        let from_lod = lod_render_geometry(lod);
        if !from_lod.1.is_empty() && !from_lod.3.is_empty() {
            return from_lod;
        }
    }
    base
}

/// Rebuild base-mesh style points/wedges/triangles/influences (one point per
/// render vertex) from LOD render data, as the engine draws it:
/// smooth sections index the vertices the `SkinningStream` expands to, rigid
/// sections index `RigidVertexStream` and follow one bone. Both store
/// reference-pose, mesh-space positions.
fn lod_render_geometry(lod: &LodRenderData) -> BaseGeometry {
    let mut points = Vec::new();
    let mut wedges = Vec::new();
    let mut triangles = Vec::new();
    let mut influences = Vec::new();

    // Skinning data, as observed in the files: per wedge either
    // 0xFnnnnnnn = copy the n/6-th stored vertex, then U, V; or influence
    // dwords [bit31 store flag | (count-1) << 28 | weight*65535 << 12 |
    // bone*6], then U, V. Each non-copy wedge consumes the next SkinPoint.
    // 0xFFFFFFFF ends the stream.
    let s = &lod.skinning;
    let mut stored: Vec<(u32, usize, usize)> = Vec::new(); // (point, first inf, inf count)
    let mut next_point = 0usize;
    let mut i = 0usize;
    while let Some(&dw) = s.get(i) {
        if dw == 0xFFFF_FFFF {
            break;
        }
        let (point, uv_at) = if dw >= 0xF000_0000 {
            let Some(&(point, first, count)) = stored.get(((dw & 0x0FFF_FFFF) / 6) as usize) else {
                break;
            };
            let p = points.len() as u32;
            points.push(points[point as usize]);
            for k in first..first + count {
                let inf: &RawInfluence = &influences[k];
                let (weight, bone_index) = (inf.weight, inf.bone_index);
                influences.push(RawInfluence {
                    weight,
                    point_index: p,
                    bone_index,
                });
            }
            (p, i + 1)
        } else {
            let count = (((dw >> 28) & 7) + 1) as usize;
            let Some(pos) = lod.skin_points.get(next_point) else {
                break;
            };
            next_point += 1;
            let p = points.len() as u32;
            points.push(*pos);
            let first = influences.len();
            for &w in s.iter().skip(i).take(count) {
                influences.push(RawInfluence {
                    weight: ((w & 0x0FFF_FFFF) >> 12) as f32 / 65535.0,
                    point_index: p,
                    bone_index: ((w & 0x0FFF) / 6) as u16,
                });
            }
            if dw & 0x8000_0000 != 0 {
                stored.push((p, first, influences.len() - first));
            }
            (p, i + count)
        };
        let (Some(&u), Some(&v)) = (s.get(uv_at), s.get(uv_at + 1)) else {
            points.pop();
            break;
        };
        wedges.push(RawWedge {
            i_vertex: point,
            u: f32::from_bits(u),
            v: f32::from_bits(v),
        });
        i = uv_at + 2;
    }
    let smooth_wedges = wedges.len() as u32;
    for sec in &lod.smooth_sections {
        let first = sec.first_face as usize * 3;
        let run = lod
            .smooth_indices
            .get(first..first + sec.num_faces as usize * 3)
            .unwrap_or(&[]);
        for tri in run.as_chunks::<3>().0 {
            if tri.iter().all(|&w| (w as u32) < smooth_wedges) {
                triangles.push(RawTriangle {
                    wedge_index: [tri[0] as u32, tri[1] as u32, tri[2] as u32],
                    mat_index: sec.material_index as u8,
                    _aux_mat_index: 0,
                    _smoothing_groups: 0,
                });
            }
        }
    }

    // Rigid sections: one render vertex per referenced (stream vertex, bone).
    let mut rigid_map: HashMap<(u16, u16), u32> = HashMap::new();
    for sec in &lod.rigid_sections {
        let first = sec.first_index as usize;
        let run = lod
            .rigid_indices
            .get(first..first + sec.num_faces as usize * 3)
            .unwrap_or(&[]);
        for tri in run.as_chunks::<3>().0 {
            let mut wedge_index = [0u32; 3];
            for (dst, &vi) in wedge_index.iter_mut().zip(tri) {
                let Some(&(pos, uv)) = lod.rigid_verts.get(vi as usize) else {
                    continue;
                };
                *dst = *rigid_map.entry((vi, sec.bone_index)).or_insert_with(|| {
                    let p = points.len() as u32;
                    points.push(FVector {
                        x: pos[0],
                        y: pos[1],
                        z: pos[2],
                    });
                    influences.push(RawInfluence {
                        weight: 1.0,
                        point_index: p,
                        bone_index: sec.bone_index,
                    });
                    wedges.push(RawWedge {
                        i_vertex: p,
                        u: uv[0],
                        v: uv[1],
                    });
                    wedges.len() as u32 - 1
                });
            }
            if tri.iter().all(|&vi| (vi as usize) < lod.rigid_verts.len()) {
                triangles.push(RawTriangle {
                    wedge_index,
                    mat_index: sec.material_index as u8,
                    _aux_mat_index: 0,
                    _smoothing_groups: 0,
                });
            }
        }
    }
    (points, wedges, triangles, influences)
}

// ---------------------------------------------------------------------------
// IR building
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn build_mesh(
    export: &ExportEntry,
    skeleton: IrSkeleton,
    points: Vec<FVector>,
    wedges: Vec<RawWedge>,
    triangles: Vec<RawTriangle>,
    influences: Vec<RawInfluence>,
    materials: Vec<RawMaterial>,
    textures: Vec<i32>,
) -> Result<IrSkeletalMesh> {
    if wedges.iter().any(|w| w.i_vertex as usize >= points.len())
        || triangles
            .iter()
            .any(|t| t.wedge_index.iter().any(|&i| i as usize >= wedges.len()))
    {
        return Err(ParseError::InvalidData {
            offset: export.serial_offset.max(0) as u64,
            message: format!(
                "SkeletalMesh {} has an invalid point or wedge index",
                export.object_name
            ),
        });
    }
    // Group influences by point index, highest weight first (IR keeps up to 8).
    let mut per_point: Vec<Vec<IrInfluence>> = vec![Vec::new(); points.len()];
    for inf in &influences {
        if let Some(list) = per_point.get_mut(inf.point_index as usize) {
            list.push(IrInfluence {
                bone: inf.bone_index as u32,
                weight: inf.weight,
            });
        }
    }
    for list in &mut per_point {
        list.sort_by(|a, b| {
            b.weight
                .partial_cmp(&a.weight)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        list.truncate(8);
    }

    let mut mesh = IrSkeletalMesh::new(export.object_name.clone());
    mesh.meters_per_uu = crate::ir::METERS_PER_UU_UE1_UE2;
    mesh.skeleton = skeleton;

    // One render vertex per wedge.
    for w in &wedges {
        let p = points[w.i_vertex as usize];
        let mut vertex = IrVertex::new([p.x, p.y, p.z], [w.u, w.v]);
        vertex.influences = per_point[w.i_vertex as usize].clone();
        mesh.add_vertex(vertex);
    }

    // Indices in stored order (no mirror swap for UE2), grouped by material.
    let mut by_material: HashMap<u8, Vec<u32>> = HashMap::new();
    let mut order: Vec<u8> = Vec::new();
    for tri in &triangles {
        let slot = by_material.entry(tri.mat_index).or_insert_with(|| {
            order.push(tri.mat_index);
            Vec::new()
        });
        slot.extend(tri.wedge_index);
    }
    let mut indices = Vec::new();
    for mat in order {
        let run = by_material.remove(&mat).unwrap_or_default();
        let first = indices.len() as u32;
        let count = run.len() as u32;
        indices.extend(run);
        mesh.sections.push(IrMeshSection {
            material_index: mat as i32,
            first_index: first,
            index_count: count,
        });
    }
    mesh.indices = indices;

    mesh.materials = materials
        .iter()
        .map(|m| IrMeshMaterial {
            poly_flags: m.poly_flags,
            texture_ref: textures.get(m.texture_index as usize).copied().unwrap_or(0),
            skin_index: m.texture_index,
        })
        .collect();

    Ok(mesh)
}

/// Skip everything after the last parsed field to the end of the export. The
/// reader is bounded to the export's own byte slice, so this is simply a seek
/// to the slice end (consuming the deferred collision/physics tail).
fn skip_to_export_end(r: &mut PkgReader<'_>) -> Result<()> {
    r.seek(r.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skeleton_rejects_invalid_parents_and_accepts_multiple_roots() {
        let mut pkg = Package::parse(&crate::package::build_minimal_ue1_package()).unwrap();
        pkg.header.generation = crate::package::EngineGeneration::Ue2;
        pkg.header.version = 128;
        let read = |parents: &[i32]| {
            let mut data = vec![parents.len() as u8];
            for parent in parents {
                data.extend([0; 53]); // name, flags, joint pose, child count
                data.extend(parent.to_le_bytes());
            }
            read_ref_skeleton(&mut PkgReader::new(&data, &pkg), &pkg)
        };
        assert_eq!(read(&[0, 1, 1]).unwrap().root_indices(), [0, 1]);
        assert!(matches!(read(&[0, 2]), Err(ParseError::InvalidData { .. })));
        assert_eq!(read(&[1, 0]).unwrap().root_indices(), [0]);
        assert!(matches!(
            read(&[0, 2, 1]),
            Err(ParseError::InvalidData { .. })
        ));
        assert!(read(&[0, 2, 0]).is_ok());
    }

    #[test]
    fn skeletal_mesh_rejects_invalid_point_and_wedge_indices() {
        let pkg = Package::parse(&crate::package::build_minimal_ue1_package()).unwrap();
        let read = |point, wedge| {
            let points = vec![vector(0., 0., 0.), vector(1., 0., 0.), vector(0., 1., 0.)];
            let wedges = [0, 1, point].map(|i_vertex| RawWedge {
                i_vertex,
                u: 0.,
                v: 0.,
            });
            let tri = RawTriangle {
                wedge_index: [0, 1, wedge],
                mat_index: 0,
                _aux_mat_index: 0,
                _smoothing_groups: 0,
            };
            build_mesh(
                &pkg.exports[0],
                IrSkeleton::new(),
                points,
                wedges.into(),
                vec![tri],
                vec![],
                vec![],
                vec![],
            )
        };
        assert_eq!(read(2, 2).unwrap().indices, [0, 1, 2]);
        assert!(matches!(read(3, 2), Err(ParseError::InvalidData { .. })));
        assert!(matches!(read(2, 3), Err(ParseError::InvalidData { .. })));
    }

    #[test]
    fn uc2_lod_tail_preserves_group_alignment() {
        for (version, licensee, flag, stride) in [
            (150, 1, None, 30),
            (151, 1, Some(0_i32), 22),
            (151, 1, Some(1), 0),
            (151, 0, None, 64),
        ] {
            let mut pkg = Package::parse(&crate::package::build_minimal_ue1_package()).unwrap();
            pkg.header.generation = crate::package::EngineGeneration::Ue2;
            pkg.header.version = version;
            pkg.header.licensee_version = licensee;
            // Three vectors, two empty arrays, an integer and three floats.
            let mut data = vec![0; 36 + 8 + 16];
            if let Some(value) = flag {
                data.extend(value.to_le_bytes());
            }
            if stride > 0 {
                data.extend(2_i32.to_le_bytes());
                data.extend(vec![0xab; 2 * stride]);
            }
            data.extend(1_i32.to_le_bytes()); // one group
            data.extend(0_u16.to_le_bytes());
            data.extend(1_i32.to_le_bytes());
            data.extend(7_u16.to_le_bytes());
            data.push(0xcd);
            let mut reader = PkgReader::new(&data, &pkg);
            skip_uc2_lod_tail(&mut reader).unwrap();
            assert_eq!(reader.read_u8().unwrap(), 0xcd);
            let mut short = PkgReader::new(&data[..data.len() - 2], &pkg);
            assert!(skip_uc2_lod_tail(&mut short).is_err());
        }
    }

    fn vector(x: f32, y: f32, z: f32) -> FVector {
        FVector { x, y, z }
    }

    fn section(material_index: u16, first: u16, bone_index: u16, num_faces: u16) -> RawSection {
        RawSection {
            material_index,
            first_index: first * 3,
            bone_index,
            first_face: first,
            num_faces,
        }
    }

    #[test]
    fn base_mesh_without_weights_takes_the_lod_weights() {
        let lod = LodRenderData {
            skinning: vec![0x8000_0000 | (65535 << 12) | (2 * 6), 0, 0, 0xFFFF_FFFF],
            skin_points: vec![vector(1.0, 2.0, 3.0)],
            smooth_sections: vec![section(0, 0, 0, 1)],
            rigid_sections: vec![],
            smooth_indices: vec![0, 0, 0],
            rigid_indices: vec![],
            rigid_verts: vec![],
        };
        let unweighted = || {
            let wedge = RawWedge {
                i_vertex: 0,
                u: 0.0,
                v: 0.0,
            };
            (
                vec![vector(9.0, 9.0, 9.0)],
                vec![wedge],
                Vec::new(),
                Vec::new(),
            )
        };
        let (_, wedges, _, influences) = pick_geometry(unweighted(), Some(&lod), false);
        assert_eq!(wedges.len(), 1);
        assert_eq!(influences.len(), 1);
        assert_eq!(influences[0].bone_index, 2);
        // No LOD to take weights from: keep the base mesh as it is.
        let (points, _, _, influences) = pick_geometry(unweighted(), None, false);
        assert_eq!(points, vec![vector(9.0, 9.0, 9.0)]);
        assert!(influences.is_empty());
    }

    /// Legacy layout (mesh `Version` 1): entry `m` of the weight indices
    /// lists points with `m + 1` influences; single influences weigh 1.0
    /// whatever is stored, and an unknown bone loses its weight.
    #[test]
    fn unwinds_legacy_weights() {
        let multi_blends = vec![(vec![5, 6], 0), (vec![2], 2), (Vec::new(), 4)];
        let weights = vec![(123, 3), (0, 9), (0x4000, 1), (0xBFFF, 2)];
        let got: Vec<_> = legacy_influences(&multi_blends, &weights, 4)
            .iter()
            .map(|i| {
                (
                    i.point_index,
                    i.bone_index,
                    (i.weight * 100.0).round() as i32,
                )
            })
            .collect();
        assert_eq!(got, vec![(5, 3, 100), (6, 0, 0), (2, 1, 25), (2, 2, 75)]);
        // A run past the stored weights ends the unwind.
        assert_eq!(legacy_influences(&[(vec![1, 2], 3)], &weights, 4).len(), 1);
    }

    #[test]
    fn decodes_skinning_stream_and_rigid_sections() {
        let f = |x: f32| x.to_bits();
        let lod = LodRenderData {
            skinning: vec![
                // Wedge 0: one influence (bone 2), stored for reuse.
                0x8000_0000 | (65535 << 12) | (2 * 6),
                f(0.1),
                f(0.2),
                // Wedge 1: two influences, bones 1 and 3, half each.
                0x1000_0000 | (32768 << 12) | 6,
                (32767 << 12) | (3 * 6),
                f(0.3),
                f(0.4),
                // Wedge 2: copy of stored vertex 0 with its own UV.
                0xF000_0000,
                f(0.5),
                f(0.6),
                0xFFFF_FFFF,
            ],
            skin_points: vec![vector(1.0, 2.0, 3.0), vector(4.0, 5.0, 6.0)],
            smooth_sections: vec![section(1, 0, 0, 1)],
            rigid_sections: vec![section(0, 0, 7, 1)],
            smooth_indices: vec![0, 1, 2],
            rigid_indices: vec![1, 0, 1],
            rigid_verts: vec![([7.0, 8.0, 9.0], [0.7, 0.8]), ([1.0, 1.0, 1.0], [0.0, 0.0])],
        };
        let (points, wedges, triangles, influences) = lod_render_geometry(&lod);

        assert_eq!(wedges.len(), 5);
        assert_eq!(points[wedges[2].i_vertex as usize], vector(1.0, 2.0, 3.0));
        assert_eq!((wedges[2].u, wedges[2].v), (0.5, 0.6));
        assert_eq!(points[wedges[1].i_vertex as usize], vector(4.0, 5.0, 6.0));
        let bones = |p: u32| {
            influences
                .iter()
                .filter(|i| i.point_index == p)
                .map(|i| (i.bone_index, (i.weight * 100.0).round() as i32))
                .collect::<Vec<_>>()
        };
        assert_eq!(bones(wedges[0].i_vertex), vec![(2, 100)]);
        assert_eq!(bones(wedges[1].i_vertex), vec![(1, 50), (3, 50)]);
        assert_eq!(bones(wedges[2].i_vertex), vec![(2, 100)]);

        assert_eq!(triangles.len(), 2);
        assert_eq!(triangles[0].wedge_index, [0, 1, 2]);
        assert_eq!(triangles[0].mat_index, 1);
        // Rigid: stream vertices 1 and 0 become new wedges 3 and 4 on bone 7.
        assert_eq!(triangles[1].wedge_index, [3, 4, 3]);
        assert_eq!(triangles[1].mat_index, 0);
        assert_eq!(points[wedges[4].i_vertex as usize], vector(7.0, 8.0, 9.0));
        assert_eq!(bones(wedges[3].i_vertex), vec![(7, 100)]);
    }

    /// On a stock mesh (base mesh present) the LOD 0 render-data path must
    /// rebuild the same faces (positions, UVs, materials) and main bones as
    /// the base mesh. Weights differ slightly: the stream stores 16-bit
    /// weights and the LOD build drops tiny influences.
    #[test]
    fn lod_render_geometry_matches_base_mesh_on_real_character() {
        let Some(path) =
            crate::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), "HumanFemaleA.ukx")
        else {
            return;
        };
        let bytes = std::fs::read(&path).expect("read HumanFemaleA.ukx");
        let pkg = Package::parse(&bytes).expect("parse");
        let mut checked = 0;
        for export in &pkg.exports {
            if !crate::assets::common::export_class_name(&pkg, export)
                .eq_ignore_ascii_case("SkeletalMesh")
            {
                continue;
            }
            let (base, _) = parse_skeletal_mesh_with(&pkg, export, &bytes, false).unwrap();
            let (lod, _) = parse_skeletal_mesh_with(&pkg, export, &bytes, true).unwrap();
            assert_eq!(base.materials.len(), lod.materials.len());
            // Triangles as (material, [(position, uv, main bone); 3]), sorted.
            let tris = |m: &IrSkeletalMesh| {
                let key = |v: u32| {
                    let v = &m.vertices[v as usize];
                    (
                        v.position.map(|c| (c * 100.0).round() as i64),
                        v.uv.map(|c| (c * 10000.0).round() as i64),
                        v.influences.first().map(|i| i.bone),
                    )
                };
                let mut out = Vec::new();
                for sec in &m.sections {
                    let first = sec.first_index as usize;
                    let run = &m.indices[first..first + sec.index_count as usize];
                    for t in run.as_chunks::<3>().0 {
                        let mut k = [key(t[0]), key(t[1]), key(t[2])];
                        // Rotate so the smallest key leads (winding preserved).
                        let min = (0..3).min_by_key(|&i| k[i]).unwrap();
                        k.rotate_left(min);
                        out.push((sec.material_index, k));
                    }
                }
                out.sort();
                out
            };
            let (a, b) = (tris(&base), tris(&lod));
            assert!(!a.is_empty());
            assert!(a == b, "{}", export.object_name);
            checked += 1;
        }
        assert!(checked > 0);
    }
}
