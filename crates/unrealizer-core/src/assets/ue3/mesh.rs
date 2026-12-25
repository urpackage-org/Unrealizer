// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE3 `USkeletalMesh` deserialization (UEViewer `UnMesh3.cpp` /
//! `UnMesh3.h`): GPU-vertex-stream LOD geometry plus the embedded reference
//! skeleton.
//!
//! Field order follows `USkeletalMesh3::Serialize` exactly. The script-defined
//! fields (`LODInfo`, `Sockets`, `bHasVertexColors`) arrive first as a property
//! tag list; the native tail is `Bounds`, `Materials`, `MeshOrigin`,
//! `RotOrigin`, `RefSkeleton`, `SkeletalDepth`, then `LODModels`.
//!
//! Geometry is materialized from LOD 0's GPU skin vertex buffer
//! (`FGPUVert3Half` / `FGPUVert3Float`) plus the index buffer (`uint16` below
//! 806, `FMultisizeIndexContainer` from 806) and `FSkelMeshSection3` runs.
//! Covers package versions 493..=868 (UT3 is 512, UDK 2009-2015 is 648..=868).

use std::collections::HashMap;

use crate::assets::common::{export_reader, safe_vec_capacity, PkgReader};
use crate::error::{ParseError, Result};
use crate::ir::{
    IrBone, IrInfluence, IrMeshMaterial, IrMeshSection, IrSkeletalMesh, IrSkeleton, IrSocket,
    IrVertex,
};
use crate::package::{ExportEntry, Package};

use super::props;

/// `FSkelMeshSection3`: a material-slot run of triangles.
struct RawSection {
    material_index: i16,
    first_index: i32,
    num_triangles: i32,
}

/// `FSkelMeshChunk3`: a vertex range + bone map.
struct RawChunk {
    first_vertex: i32,
    num_rigid_verts: i32,
    num_soft_verts: i32,
    bones: Vec<i16>,
}

/// `FMeshBone` (UE1-3): name, flags, bind-pose joint position, hierarchy.
struct RawBone {
    name: String,
    parent: i32,
    position: [f32; 3],
    orientation: [f32; 4],
}

/// Parse a UE3 `USkeletalMesh` export into IR (skeleton + LOD-0 geometry).
pub(super) fn parse_skeletal_mesh(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Result<IrSkeletalMesh> {
    let mut r = export_reader(pkg, export, data)?;
    props::skip_net_index(&mut r)?;

    // UObject::Serialize: script property list. Only `Sockets` is kept.
    let mut socket_refs = Vec::new();
    while let Some(tag) = props::read_tag(&mut r, pkg)? {
        if tag.name.eq_ignore_ascii_case("Sockets") {
            socket_refs = props::read_obj_array(&mut r, &tag)?;
        } else {
            props::skip_value(&mut r, &tag)?;
        }
    }

    // Bounds: FBoxSphereBounds (Origin + BoxExtent + SphereRadius).
    let _origin = r.read_fvector()?;
    let _box_extent = r.read_fvector()?;
    let _sphere_radius = r.read_f32()?;

    // Materials: TArray<UObject*> (package indices).
    let material_count = read_count(&mut r)?;
    let mut materials = Vec::with_capacity(safe_vec_capacity(material_count, r.remaining(), 4));
    for i in 0..material_count {
        // The slot keeps the UE3 material reference; the closure resolves it
        // to the material's diffuse texture.
        materials.push(IrMeshMaterial {
            texture_ref: r.read_i32()?,
            skin_index: i as i32,
            ..Default::default()
        });
    }

    let mesh_origin = r.read_fvector()?;
    let rot_origin = r.read_frotator()?;

    // RefSkeleton + SkeletalDepth.
    let bones = read_ref_skeleton(&mut r, pkg)?;
    let _skeletal_depth = r.read_i32()?;

    let mut mesh = IrSkeletalMesh::new(export.object_name.clone());
    mesh.meters_per_uu = crate::ir::METERS_PER_UU_UE3;
    mesh.materials = materials;
    mesh.skeleton = build_skeleton(bones)?;
    if pkg.header.is_early_ue3_proto() {
        // Early UE3 still draws through `Origin`/`RotOrigin` like UE2 (the ActorX
        // meshes lie on their back with roll/pitch set): keep it so views
        // and exports stand the model up.
        mesh.legacy_placement = Some(crate::ir::mesh::LegacyMeshPlacement {
            origin: [mesh_origin.x, mesh_origin.y, mesh_origin.z],
            rotation: [rot_origin.pitch, rot_origin.yaw, rot_origin.roll],
            scale: [1.0; 3],
        });
        super::early::read_lod_models(&mut r, &mut mesh)?;
        return Ok(mesh);
    }

    // LODModels.
    let lod_count = read_count(&mut r)?;

    if lod_count == 0 {
        return Ok(mesh);
    }
    // LOD 0 is the render geometry; later LODs are not read.
    let lod0 = read_lod_model(&mut r)?;
    build_geometry(&mut mesh, &lod0)?;
    mesh.sockets = socket_refs
        .iter()
        .filter_map(|&s| read_socket(pkg, data, s, &mesh.skeleton))
        .collect();

    Ok(mesh)
}

/// A `SkeletalMeshSocket` export: `SocketName`, `BoneName`,
/// `RelativeLocation` (FVector) and `RelativeRotation` (FRotator, 65536 units
/// per turn). Sockets on bones the skeleton lacks are dropped.
fn read_socket(
    pkg: &Package,
    data: &[u8],
    reference: i32,
    skeleton: &IrSkeleton,
) -> Option<IrSocket> {
    let export = pkg.exports.get(usize::try_from(reference - 1).ok()?)?;
    let mut r = export_reader(pkg, export, data).ok()?;
    props::skip_net_index(&mut r).ok()?;
    let (mut name, mut bone) = (export.object_name.clone(), None);
    let mut translation = [0.0; 3];
    let mut rotator = [0i32; 3];
    while let Some(tag) = props::read_tag(&mut r, pkg).ok()? {
        let start = r.pos();
        match tag.name.as_str() {
            "SocketName" => name = props::read_fname_value(&mut r, pkg, &tag).ok()?,
            "BoneName" => bone = Some(props::read_fname_value(&mut r, pkg, &tag).ok()?),
            "RelativeLocation" => {
                let v = r.read_fvector().ok()?;
                translation = [v.x, v.y, v.z];
            }
            "RelativeRotation" => {
                for c in &mut rotator {
                    *c = r.read_i32().ok()?;
                }
            }
            _ => {}
        }
        r.seek(start).ok()?;
        props::skip_value(&mut r, &tag).ok()?;
    }
    let bone = skeleton.bone_index(&bone?)?;
    Some(IrSocket {
        name,
        bone: bone as u32,
        translation,
        rotation: rotator_to_quat(rotator),
    })
}

/// `FRotator` (Pitch, Yaw, Roll) to a quaternion, as UE's `FRotator::Quaternion`.
fn rotator_to_quat([pitch, yaw, roll]: [i32; 3]) -> [f32; 4] {
    let half = |v: i32| v as f32 * std::f32::consts::PI / 65536.0;
    let (sp, cp) = half(pitch).sin_cos();
    let (sy, cy) = half(yaw).sin_cos();
    let (sr, cr) = half(roll).sin_cos();
    [
        cr * sp * sy - sr * cp * cy,
        -cr * sp * cy - sr * cp * sy,
        cr * cp * sy - sr * sp * cy,
        cr * cp * cy + sr * sp * sy,
    ]
}

// ---------------------------------------------------------------------------
// Skeleton
// ---------------------------------------------------------------------------

/// `FMeshBone`: FName, flags, `VJointPos` (orientation + position + length +
/// size), then NumChildren and ParentIndex. UE3 has no X-mirror.
fn read_ref_skeleton(r: &mut PkgReader<'_>, pkg: &Package) -> Result<Vec<RawBone>> {
    let count = read_count(r)?;
    let mut bones = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), 32));
    for i in 0..count {
        let name = super::read_fname(r, pkg)?;
        let _flags = r.read_u32()?;
        let orientation = r.read_fquat()?;
        let position = r.read_fvector()?;
        // VJointPos drops Length/Size from ArVer 224.
        if r.version < 224 {
            r.skip(16)?;
        }
        let _num_children = r.read_i32()?;
        let parent_index = r.read_i32()?;
        // BoneColor (FColor, default 0xFFFFFFFF) added at UE3 package version 515.
        if r.version >= 515 {
            let _bone_color = r.read_u32()?;
        }

        // Root bone is index 0 with a self-referencing (or -1) ParentIndex.
        let parent = if i == 0 || parent_index == i as i32 {
            -1
        } else {
            parent_index
        };
        // UE3 bind rotations already use Standard IR for every bone.
        bones.push(RawBone {
            name,
            parent,
            position: [position.x, position.y, position.z],
            orientation: [orientation.x, orientation.y, orientation.z, orientation.w],
        });
    }
    Ok(bones)
}

fn build_skeleton(bones: Vec<RawBone>) -> Result<IrSkeleton> {
    let mut skeleton = IrSkeleton::new();
    for b in bones {
        let mut bone = IrBone::new(b.name, b.parent);
        bone.bind_translation = b.position;
        bone.bind_rotation = b.orientation;
        skeleton.add_bone(bone);
    }
    Ok(skeleton)
}

// ---------------------------------------------------------------------------
// FStaticLODModel3
// ---------------------------------------------------------------------------

/// Fully-parsed LOD 0 data used to build IR geometry.
struct LodModel {
    sections: Vec<RawSection>,
    indices: Vec<u32>,
    chunks: Vec<RawChunk>,
    vertices: Vec<LodVertex>,
}

/// One materialized GPU-skin vertex.
struct LodVertex {
    position: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
    /// `(local_bone_index, weight)` slots; local indices are remapped through
    /// the owning chunk's bone map when building IR.
    influences: Vec<(u8, u8)>,
}

/// `FStaticLODModel3::Serialize`. Only LOD 0 is read, so everything after the
/// GPU skin buffer (vertex colors, extra influences) is left unread.
fn read_lod_model(r: &mut PkgReader<'_>) -> Result<LodModel> {
    let version = r.version;
    if version < 333 {
        return Err(ParseError::Unsupported(format!(
            "UE3 skeletal mesh without a GPU skin buffer (package version {version} < 333)"
        )));
    }

    let section_count = read_count(r)?;
    let mut sections = Vec::with_capacity(safe_vec_capacity(section_count, r.remaining(), 8));
    for _ in 0..section_count {
        sections.push(read_section(r)?);
    }

    // FSkelIndexBuffer3: 16-bit indices below version 806; `FMultisizeIndexContainer`
    // from version 806 (`f0: i32`, `ItemSize: u8` = 2 or 4).
    let indices = read_skel_index_buffer(r)?;

    if version < 686 {
        let f68 = read_count(r)?; // TArray<uint16>
        r.skip(f68 as u64 * 2)?;
    }
    let used_bones = read_count(r)?; // TArray<int16>
    r.skip(used_bones as u64 * 2)?;
    if version < 686 {
        let f74 = read_count(r)?; // TArray<byte>
        r.skip(f74 as u64)?;
    }

    let chunk_count = read_count(r)?;
    let mut chunks = Vec::with_capacity(safe_vec_capacity(chunk_count, r.remaining(), 16));
    for _ in 0..chunk_count {
        chunks.push(read_chunk(r)?);
    }
    let _f80 = r.read_i32()?;
    let _num_vertices = r.read_i32()?;

    if version < 686 {
        let edges = read_count(r)?; // TArray<FEdge3>, 16 bytes each
        r.skip(edges as u64 * 16)?;
    }
    let f24 = read_count(r)?; // RequiredBones: TArray<byte>
    r.skip(f24 as u64)?;

    // FWordBulkData (uint16 per vertex): header + inline payload.
    let flags = r.read_u32()?;
    let _element_count = r.read_i32()?;
    let size_on_disk = r.read_i32()?;
    let _offset = r.read_i32()?;
    if flags & (BULKDATA_STORE_IN_SEPARATE_FILE | BULKDATA_UNUSED) == 0 {
        r.skip(size_on_disk.max(0) as u64)?;
    }

    if version >= 709 {
        let _lod_uv_sets = r.read_i32()?;
    }

    let vertices = read_gpu_skin(r)?;

    Ok(LodModel {
        sections,
        indices,
        chunks,
        vertices,
    })
}

const BULKDATA_STORE_IN_SEPARATE_FILE: u32 = 0x01;
const BULKDATA_UNUSED: u32 = 0x20;

/// `FSkelIndexBuffer3` / `FMultisizeIndexContainer` (UEViewer `UnMesh3.cpp`).
fn read_skel_index_buffer(r: &mut PkgReader<'_>) -> Result<Vec<u32>> {
    let version = r.version;
    let item_size = if version >= 806 {
        let _f0 = r.read_i32()?;
        r.read_u8()?
    } else {
        2
    };
    let indices = if item_size == 2 {
        let count = read_bulk_count(r, 2)?;
        let mut out = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), 2));
        for _ in 0..count {
            out.push(r.read_u16()? as u32);
        }
        out
    } else {
        let count = read_bulk_count(r, 4)?;
        let mut out = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), 4));
        for _ in 0..count {
            out.push(r.read_u32()?);
        }
        out
    };
    if version < 297 {
        r.read_i32()?;
    }
    Ok(indices)
}

/// `TArray::BulkSerialize` (ArVer >= 453): an `ElementSize` int32 precedes
/// the usual count. Checks the element size matches `expected`.
fn read_bulk_count(r: &mut PkgReader<'_>, expected: i32) -> Result<usize> {
    if r.version >= 453 {
        let element_size = r.read_i32()?;
        if element_size != expected {
            return Err(ParseError::InvalidData {
                offset: r.pos(),
                message: format!("UE3 bulk array element size {element_size}, expected {expected}"),
            });
        }
    }
    read_count(r)
}

fn read_section(r: &mut PkgReader<'_>) -> Result<RawSection> {
    let material_index = r.read_i16()?;
    let _chunk_index = r.read_i16()?;
    let first_index = r.read_i32()?;
    // NumTriangles is uint16 below version 806, int32 at/after it.
    let num_triangles = if r.version < 806 {
        r.read_u16()? as i32
    } else {
        r.read_i32()?
    };
    // unk2 (bCastShadow byte) from version 599.
    if r.version >= 599 {
        let _unk2 = r.read_u8()?;
    }
    Ok(RawSection {
        material_index,
        first_index,
        num_triangles,
    })
}

fn read_chunk(r: &mut PkgReader<'_>) -> Result<RawChunk> {
    let first_vertex = r.read_i32()?;
    // RigidVerts / SoftVerts are serialized even when GPU skin supplies the
    // actual vertices; parse and drop their byte payloads.
    let rigid = read_count(r)?;
    skip_vertices(r, rigid, false)?;
    let soft = read_count(r)?;
    skip_vertices(r, soft, true)?;

    let bone_count = read_count(r)?;
    let mut bones = Vec::with_capacity(safe_vec_capacity(bone_count, r.remaining(), 2));
    for _ in 0..bone_count {
        bones.push(r.read_i16()?);
    }

    let (num_rigid_verts, num_soft_verts) = if r.version >= 333 {
        (r.read_i32()?, r.read_i32()?)
    } else {
        (rigid as i32, soft as i32)
    };
    let _max_influences = if r.version >= 362 { r.read_i32()? } else { 4 };

    Ok(RawChunk {
        first_vertex,
        num_rigid_verts,
        num_soft_verts,
        bones,
    })
}

/// Skip `FRigidVertex3` (soft = false) or `FSoftVertex3` (soft = true) items:
/// Pos, Normal[3], UV[NumUVSets] floats, Color (>= 710), then influences.
fn skip_vertices(r: &mut PkgReader<'_>, count: usize, soft: bool) -> Result<()> {
    let num_uv: u64 = if r.version >= 709 { 4 } else { 1 };
    let color: u64 = if r.version >= 710 { 4 } else { 0 };
    let influences: u64 = if soft { 8 } else { 1 };
    r.skip(count as u64 * (12 + 12 + num_uv * 8 + color + influences))
}

/// Read the GPU skin vertex buffer (`FSkeletalMeshVertexBuffer3`). PC builds
/// never use packed positions (UEViewer forces `bUsePackedPosition` off), so
/// a vertex is `FGPUVert3Half` or `FGPUVert3Float` by `bUseFullPrecisionUVs`.
fn read_gpu_skin(r: &mut PkgReader<'_>) -> Result<Vec<LodVertex>> {
    let version = r.version;
    if version < 493 {
        // Pre-493 UE3 serializes a BulkSerialize TArray<FSoftVertex3> instead
        // of FSkeletalMeshVertexBuffer3 (UEViewer `UnMesh3.cpp`).
        let num_uv_sets: usize = if version >= 709 { 4 } else { 1 };
        let color_bytes: i32 = if version >= 710 { 4 } else { 0 };
        let stride = 12 + 12 + (num_uv_sets as i32) * 8 + color_bytes + 8;
        let count = read_bulk_count(r, stride)?;
        let mut vertices =
            Vec::with_capacity(safe_vec_capacity(count, r.remaining(), stride as usize));
        for _ in 0..count {
            let pos = r.read_fvector()?;
            let _tangent = r.read_u32()?;
            let _binormal = r.read_u32()?;
            let normal = r.read_u32()?;
            let mut uv = [0.0f32; 2];
            for i in 0..num_uv_sets {
                let (u, v) = (r.read_f32()?, r.read_f32()?);
                if i == 0 {
                    uv = [u, v];
                }
            }
            if version >= 710 {
                let _color = r.read_u32()?;
            }
            let mut bone_indices = [0u8; 4];
            let mut bone_weights = [0u8; 4];
            for b in &mut bone_indices {
                *b = r.read_u8()?;
            }
            for w in &mut bone_weights {
                *w = r.read_u8()?;
            }
            let influences = (0..4)
                .filter(|&i| bone_weights[i] != 0)
                .map(|i| (bone_indices[i], bone_weights[i]))
                .collect();
            vertices.push(LodVertex {
                position: [pos.x, pos.y, pos.z],
                normal: unpack_normal(normal),
                uv,
                influences,
            });
        }
        return Ok(vertices);
    }

    let num_uv_sets = if version >= 709 { r.read_i32()? } else { 1 };
    if !(1..=8).contains(&num_uv_sets) {
        return Err(ParseError::InvalidData {
            offset: r.pos(),
            message: format!("implausible UE3 GPU UV set count {num_uv_sets}"),
        });
    }
    let full_precision = r.read_i32()? != 0;
    let (use_packed_position, mesh_extension, mesh_origin) = if version >= 592 {
        let packed = r.read_i32()? != 0;
        let ext = r.read_fvector()?;
        let orig = r.read_fvector()?;
        (packed && r.pkg().reverse_bytes, ext, orig)
    } else {
        let zero = crate::package::primitives::FVector {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        };
        (false, zero, zero)
    };

    let normals: i32 = if version < 494 { 12 } else { 8 };
    let pos_size: i32 = if use_packed_position { 4 } else { 12 };
    let uv_size: i32 = if full_precision { 8 } else { 4 };
    let count = read_bulk_count(r, normals + 8 + pos_size + uv_size * num_uv_sets)?;
    let mut vertices = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), 16));
    for _ in 0..count {
        let mut pos = None;
        if version < 592 {
            pos = Some(r.read_fvector()?);
        }
        // FGPUVert3Common: Normal[0], (Normal[1] below 494), Normal[2].
        let _tangent = r.read_u32()?;
        if version < 494 {
            let _binormal = r.read_u32()?;
        }
        let normal = r.read_u32()?;
        let mut bone_indices = [0u8; 4];
        let mut bone_weights = [0u8; 4];
        for b in &mut bone_indices {
            *b = r.read_u8()?;
        }
        for w in &mut bone_weights {
            *w = r.read_u8()?;
        }
        let pos = match pos {
            Some(p) => p,
            None if use_packed_position => {
                unpack_gpu_pos(r.read_u32()?, mesh_extension, mesh_origin)
            }
            None => r.read_fvector()?,
        };
        let mut uv = [0.0f32; 2];
        for i in 0..num_uv_sets as usize {
            let (u, v) = if full_precision {
                (r.read_f32()?, r.read_f32()?)
            } else {
                (half_to_f32(r.read_u16()?), half_to_f32(r.read_u16()?))
            };
            if i == 0 {
                uv = [u, v];
            }
        }

        let influences = (0..4)
            .filter(|&i| bone_weights[i] != 0)
            .map(|i| (bone_indices[i], bone_weights[i]))
            .collect();
        vertices.push(LodVertex {
            position: [pos.x, pos.y, pos.z],
            normal: unpack_normal(normal),
            uv,
            influences,
        });
    }
    Ok(vertices)
}

/// IEEE 754 binary16 to f32 (`FMeshUVHalf` components).
pub(crate) fn half_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((h >> 10) & 0x1F) as i32;
    let frac = (h & 0x3FF) as f32;
    match exp {
        0 => sign * frac * 2f32.powi(-24),
        31 => {
            if frac == 0.0 {
                sign * f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => sign * (1.0 + frac / 1024.0) * 2f32.powi(exp - 15),
    }
}

/// `FVectorIntervalFixed32GPU` (`X:11, Y:11, Z:10` signed bitfields).
fn unpack_gpu_pos(
    raw: u32,
    ext: crate::package::primitives::FVector,
    orig: crate::package::primitives::FVector,
) -> crate::package::primitives::FVector {
    let x = ((raw as i32) << 21) >> 21;
    let y = ((raw as i32) << 10) >> 21;
    let z = (raw as i32) >> 22;
    crate::package::primitives::FVector {
        x: (x as f32 / 1023.0) * ext.x + orig.x,
        y: (y as f32 / 1023.0) * ext.y + orig.y,
        z: (z as f32 / 511.0) * ext.z + orig.z,
    }
}

/// `FPackedNormal`: `x = (b0 / 127.5) - 1`, etc.
fn unpack_normal(data: u32) -> [f32; 3] {
    [
        ((data & 0xFF) as f32) / 127.5 - 1.0,
        (((data >> 8) & 0xFF) as f32) / 127.5 - 1.0,
        (((data >> 16) & 0xFF) as f32) / 127.5 - 1.0,
    ]
}

// ---------------------------------------------------------------------------
// IR geometry building
// ---------------------------------------------------------------------------

fn build_geometry(mesh: &mut IrSkeletalMesh, lod: &LodModel) -> Result<()> {
    // Chunk vertex ranges: each chunk owns [FirstVertex, FirstVertex +
    // NumRigidVerts + NumSoftVerts). The GPU skin vertices are indexed in the
    // same global space.
    let mut chunk_for_vertex: Vec<i32> = vec![-1; lod.vertices.len()];
    for (i, chunk) in lod.chunks.iter().enumerate() {
        let start = chunk.first_vertex as usize;
        let end = start
            .saturating_add(chunk.num_rigid_verts as usize)
            .saturating_add(chunk.num_soft_verts as usize);
        let range =
            chunk_for_vertex
                .get_mut(start..end)
                .ok_or_else(|| ParseError::InvalidData {
                    offset: 0,
                    message: format!("chunk {i} vertex range outside GPU buffer"),
                })?;
        range.fill(i as i32);
    }

    for (vi, vertex) in lod.vertices.iter().enumerate() {
        let mut out = IrVertex::new(vertex.position, vertex.uv);
        out.normal = vertex.normal;

        let chunk_index = chunk_for_vertex.get(vi).copied().unwrap_or(-1);
        let bone_map = if chunk_index >= 0 {
            lod.chunks.get(chunk_index as usize)
        } else {
            None
        };
        for &(local_bone, weight) in &vertex.influences {
            let mapped = bone_map.and_then(|chunk| chunk.bones.get(local_bone as usize));
            let skeleton_bone = match mapped {
                Some(&b) => b as i32,
                None if weight == 0 || bone_map.is_none() => local_bone as i32,
                None => {
                    return Err(ParseError::InvalidData {
                        offset: 0,
                        message: format!(
                            "vertex {vi} bone {local_bone} missing from chunk {chunk_index}"
                        ),
                    });
                }
            };
            if skeleton_bone >= 0 {
                out.influences.push(IrInfluence {
                    bone: skeleton_bone as u32,
                    weight: weight as f32 / 255.0,
                });
            }
        }
        mesh.add_vertex(out);
    }

    // Sections become index runs grouped by material slot.
    let mut by_material: HashMap<i32, Vec<u32>> = HashMap::new();
    let mut order: Vec<i32> = Vec::new();
    let mut remaining = lod.indices.len().saturating_mul(4);
    for section in &lod.sections {
        let start = section.first_index.max(0) as usize;
        let count = section.num_triangles.saturating_mul(3).max(0) as usize;
        let end = start.saturating_add(count).min(lod.indices.len());
        let slot = by_material
            .entry(section.material_index as i32)
            .or_insert_with(|| {
                order.push(section.material_index as i32);
                Vec::new()
            });
        // A malformed `first_index` past the buffer yields an empty run, and
        // truncated runs are rounded down to complete triangles.
        let lo = start.min(end);
        let tri_len = ((end - lo) / 3) * 3;
        remaining = remaining
            .checked_sub(tri_len)
            .ok_or_else(|| ParseError::InvalidData {
                offset: 0,
                message: "excessive skeletal mesh section overlap".into(),
            })?;
        slot.extend_from_slice(&lod.indices[lo..lo + tri_len]);
    }

    let mut indices = Vec::new();
    for mat in order {
        let run = by_material.remove(&mat).unwrap_or_default();
        if run.is_empty() {
            continue;
        }
        let first = indices.len() as u32;
        let count = run.len() as u32;
        indices.extend(run);
        mesh.sections.push(IrMeshSection {
            material_index: mat,
            first_index: first,
            index_count: count,
        });
    }
    if indices.iter().any(|&i| i as usize >= mesh.vertices.len()) {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "skeletal mesh index out of range".into(),
        });
    }
    mesh.indices = indices;

    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn read_count(r: &mut PkgReader<'_>) -> Result<usize> {
    let off = r.pos();
    let count = r.read_i32()?;
    let n = checked_count(off, count)?;
    if n > r.remaining() {
        return Err(ParseError::InvalidData {
            offset: off,
            message: format!(
                "UE3 array count {n} exceeds remaining {} bytes",
                r.remaining()
            ),
        });
    }
    Ok(n)
}

fn checked_count(offset: u64, count: i32) -> Result<usize> {
    if !(0..=100_000_000).contains(&count) {
        return Err(ParseError::InvalidData {
            offset,
            message: format!("implausible UE3 array count {count}"),
        });
    }
    Ok(count as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::{EngineGeneration, PackageHeader, PACKAGE_FILE_TAG};

    fn triangle_lod(sections: usize) -> LodModel {
        LodModel {
            vertices: (0..3)
                .map(|_| LodVertex {
                    position: [0.0; 3],
                    normal: [0.0, 0.0, 1.0],
                    uv: [0.0; 2],
                    influences: vec![(0, 255), (1, 0)],
                })
                .collect(),
            chunks: vec![RawChunk {
                first_vertex: 0,
                num_rigid_verts: 3,
                num_soft_verts: 0,
                bones: vec![2],
            }],
            indices: vec![0, 1, 2],
            sections: (0..sections)
                .map(|i| RawSection {
                    material_index: i as i16,
                    first_index: 0,
                    num_triangles: 1,
                })
                .collect(),
        }
    }

    #[test]
    fn empty_material_runs_keep_only_the_slot() {
        let mut lod = triangle_lod(2);
        lod.sections[1].first_index = 9;
        let mut mesh = IrSkeletalMesh::new("Test");
        mesh.materials = vec![IrMeshMaterial::default(); 2];
        build_geometry(&mut mesh, &lod).unwrap();
        assert_eq!(mesh.materials.len(), 2);
        assert_eq!(mesh.sections.len(), 1);
        assert_eq!(mesh.sections[0].index_count, 3);
    }

    #[test]
    fn overlapping_sections_have_a_copy_limit() {
        let build = |n| build_geometry(&mut IrSkeletalMesh::new("Test"), &triangle_lod(n));
        build(4).unwrap();
        assert!(matches!(build(5), Err(ParseError::InvalidData { .. })));
    }

    #[test]
    fn skeletal_indices_must_address_vertices() {
        let mut lod = triangle_lod(1);
        lod.indices[2] = 3;
        assert!(matches!(
            build_geometry(&mut IrSkeletalMesh::new("Test"), &lod),
            Err(ParseError::InvalidData { .. })
        ));
        lod.indices[2] = 2;
        build_geometry(&mut IrSkeletalMesh::new("Test"), &lod).unwrap();
    }

    #[test]
    fn weighted_bones_must_exist_in_the_chunk_map() {
        let mut lod = triangle_lod(1);
        let mut mesh = IrSkeletalMesh::new("Test");
        build_geometry(&mut mesh, &lod).unwrap();
        assert_eq!(mesh.vertices[0].influences[0].bone, 2);
        lod.vertices[0].influences = vec![(1, 255)];
        assert!(matches!(
            build_geometry(&mut IrSkeletalMesh::new("Test"), &lod),
            Err(ParseError::InvalidData { .. })
        ));
        lod.chunks.clear();
        build_geometry(&mut IrSkeletalMesh::new("Test"), &lod).unwrap();
    }

    #[test]
    fn overflowing_chunk_range_is_invalid() {
        let mut lod = triangle_lod(1);
        lod.chunks[0].first_vertex = 1;
        lod.chunks[0].num_rigid_verts = i32::MAX;
        assert!(matches!(
            build_geometry(&mut IrSkeletalMesh::new("Test"), &lod),
            Err(ParseError::InvalidData { .. })
        ));
    }

    fn test_pkg(version: i32, reverse_bytes: bool) -> Package {
        Package {
            header: PackageHeader {
                tag: PACKAGE_FILE_TAG,
                generation: EngineGeneration::Ue3,
                version,
                licensee_version: 0,
                legacy_file_version: 0,
                file_version_ue4: 0,
                file_version_ue5: 0,
                total_header_size: 0,
                custom_versions: Vec::new(),
                folder_name: "None".into(),
                package_flags: 0,
                name_count: 0,
                name_offset: 0,
                export_count: 0,
                export_offset: 0,
                import_count: 0,
                import_offset: 0,
                depends_offset: None,
                guid: None,
                generations: Vec::new(),
                engine_version: None,
                cooker_version: None,
                compression_flags: None,
                compressed_chunks: Vec::new(),
                bulk_data_start_offset: 0,
                soft_object_path_count: 0,
                unversioned: false,
            },
            names: Vec::new(),
            imports: Vec::new(),
            exports: Vec::new(),
            reverse_bytes,
            source_dir: None,
        }
    }

    #[test]
    fn reads_v806_multi_size_index_buffers_16_and_32_bit() {
        let pkg = test_pkg(845, false);

        // 2-byte item_size
        let mut b16 = Vec::new();
        b16.extend_from_slice(&0i32.to_le_bytes()); // f0
        b16.push(2); // item_size = 2
        b16.extend_from_slice(&2i32.to_le_bytes()); // BulkSerialize ElementSize
        b16.extend_from_slice(&3i32.to_le_bytes()); // count
        for idx in [10u16, 20, 30] {
            b16.extend_from_slice(&idx.to_le_bytes());
        }
        let mut r16 = PkgReader::new(&b16, &pkg);
        assert_eq!(read_skel_index_buffer(&mut r16).unwrap(), vec![10, 20, 30]);

        // 4-byte item_size
        let mut b32 = Vec::new();
        b32.extend_from_slice(&0i32.to_le_bytes()); // f0
        b32.push(4); // item_size = 4
        b32.extend_from_slice(&4i32.to_le_bytes()); // BulkSerialize ElementSize
        b32.extend_from_slice(&3i32.to_le_bytes()); // count
        for idx in [100_000u32, 200_000, 300_000] {
            b32.extend_from_slice(&idx.to_le_bytes());
        }
        let mut r32 = PkgReader::new(&b32, &pkg);
        assert_eq!(
            read_skel_index_buffer(&mut r32).unwrap(),
            vec![100_000, 200_000, 300_000]
        );
    }

    #[test]
    fn unpacks_fvector_interval_fixed32_gpu() {
        let ext = crate::package::primitives::FVector {
            x: 100.0,
            y: 200.0,
            z: 50.0,
        };
        let orig = crate::package::primitives::FVector {
            x: 1.0,
            y: 2.0,
            z: 3.0,
        };
        // X = 1023 (bits 0..10), Y = -1023 (bits 11..21), Z = 511 (bits 22..31)
        let x_bits = 1023u32 & 0x7FF;
        let y_bits = ((-1023i32) as u32) & 0x7FF;
        let z_bits = 511u32 & 0x3FF;
        let raw = x_bits | (y_bits << 11) | (z_bits << 22);
        let v = unpack_gpu_pos(raw, ext, orig);
        assert!((v.x - 101.0).abs() < 1e-4);
        assert!((v.y - (-198.0)).abs() < 1e-4);
        assert!((v.z - 53.0).abs() < 1e-4);
    }

    #[test]
    fn reads_pre_493_soft_vertex_gpu_skin_buffer() {
        let pkg = test_pkg(490, false);
        let mut buf = Vec::new();
        buf.extend_from_slice(&40i32.to_le_bytes()); // BulkSerialize ElementSize (FSoftVertex3)
        buf.extend_from_slice(&1i32.to_le_bytes()); // vertex count
        for f in [1.0f32, 2.0, 3.0] {
            buf.extend_from_slice(&f.to_le_bytes()); // pos
        }
        buf.extend_from_slice(&0u32.to_le_bytes()); // tangent
        buf.extend_from_slice(&0u32.to_le_bytes()); // binormal
        buf.extend_from_slice(&0x00FF_8080u32.to_le_bytes()); // normal ~ (0, 0, +1)
        buf.extend_from_slice(&0.25f32.to_le_bytes()); // u
        buf.extend_from_slice(&0.75f32.to_le_bytes()); // v
        buf.extend_from_slice(&[2, 5, 0, 0]); // bone indices
        buf.extend_from_slice(&[200, 55, 0, 0]); // bone weights

        let mut r = PkgReader::new(&buf, &pkg);
        let verts = read_gpu_skin(&mut r).unwrap();
        assert_eq!(verts.len(), 1);
        assert_eq!(verts[0].position, [1.0, 2.0, 3.0]);
        assert_eq!(verts[0].uv, [0.25, 0.75]);
        assert_eq!(verts[0].influences, vec![(2, 200), (5, 55)]);
    }
}
