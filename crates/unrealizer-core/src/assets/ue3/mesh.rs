//! UE3 `USkeletalMesh` deserialization (UEViewer `UnMesh3.cpp` /
//! `UnMesh3.h`): GPU-vertex-stream LOD geometry plus the embedded reference
//! skeleton.
//!
//! Field order follows `USkeletalMesh3::Serialize` exactly. The script-defined
//! fields (`LODInfo`, `Sockets`, `bHasVertexColors`) arrive first as a property
//! tag list; the native tail is `Bounds`, `Materials`, `MeshOrigin`,
//! `RotOrigin`, `RefSkeleton`, `SkeletalDepth`, then `LODModels`.
//!
//! Geometry is materialized from `FStaticLODModel3`'s GPU skin vertex buffer
//! (`FGPUVert3Float`, the PC/UDK full-precision path) plus the 16-bit index
//! buffer and `FSkelMeshSection3` runs. This module covers the modern UE3
//! layout (ArVer >= 686, used by UDK/UT3 and most post-2009 titles); older
//! layouts return `Unsupported` until a game adapter needs them.

use std::collections::HashMap;

use crate::assets::common::{export_reader, PkgReader};
use crate::error::{ParseError, Result};
use crate::ir::{
    IrBone, IrInfluence, IrMeshMaterial, IrMeshSection, IrSkeletalMesh, IrSkeleton, IrVertex,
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

    // UObject::Serialize: script property list. `bHasVertexColors` gates the
    // vertex-color stream; everything else here is read-and-dropped.
    let mut has_vertex_colors = false;
    while let Some(tag) = props::read_tag(&mut r, pkg)? {
        if tag.name.eq_ignore_ascii_case("bHasVertexColors") {
            has_vertex_colors = props::read_bool_value(&tag)?;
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
    let mut materials = Vec::with_capacity(material_count);
    for _ in 0..material_count {
        let _ref = r.read_i32()?;
        materials.push(IrMeshMaterial::default());
    }

    let _mesh_origin = r.read_fvector()?;
    let _rot_origin = r.read_frotator()?;

    // RefSkeleton + SkeletalDepth.
    let bones = read_ref_skeleton(&mut r, pkg)?;
    let _skeletal_depth = r.read_i32()?;

    // LODModels.
    let lod_count = read_count(&mut r)?;
    let mut mesh = IrSkeletalMesh::new(export.object_name.clone());
    mesh.materials = materials;
    mesh.skeleton = build_skeleton(bones)?;

    if lod_count == 0 {
        return Ok(mesh);
    }
    // LOD 0 is the character's render geometry; further LODs are parsed and
    // dropped for now (IR keeps a single mesh per character in Phase B).
    for lod in 0..lod_count {
        let parsed = read_lod_model(&mut r, has_vertex_colors)?;
        if lod == 0 {
            build_geometry(&mut mesh, &parsed)?;
        }
    }

    Ok(mesh)
}

// ---------------------------------------------------------------------------
// Skeleton
// ---------------------------------------------------------------------------

/// `FMeshBone`: FName, flags, `VJointPos` (orientation + position + length +
/// size), then NumChildren and ParentIndex. UE3 has no X-mirror.
fn read_ref_skeleton(r: &mut PkgReader<'_>, pkg: &Package) -> Result<Vec<RawBone>> {
    let count = read_count(r)?;
    let mut bones = Vec::with_capacity(count);
    for i in 0..count {
        let name = super::read_fname(r, pkg)?;
        let _flags = r.read_u32()?;
        let orientation = r.read_fquat()?;
        let position = r.read_fvector()?;
        let _length = r.read_f32()?;
        let _size = r.read_fvector()?;
        let _num_children = r.read_i32()?;
        let parent_index = r.read_i32()?;

        // Root bone is index 0 with a self-referencing (or -1) ParentIndex.
        let parent = if i == 0 || parent_index == i as i32 {
            -1
        } else {
            parent_index
        };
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

fn read_lod_model(r: &mut PkgReader<'_>, has_vertex_colors: bool) -> Result<LodModel> {
    let version = r.version;
    if version < 686 {
        return Err(ParseError::Unsupported(format!(
            "UE3 skeletal mesh LOD model for package version {version} (< 686) is not implemented yet"
        )));
    }

    // Sections.
    let section_count = read_count(r)?;
    let mut sections = Vec::with_capacity(section_count);
    for _ in 0..section_count {
        sections.push(read_section(r)?);
    }

    // Index buffer (FSkelIndexBuffer3): 16-bit indices below version 806.
    let index_count = read_count(r)?;
    let mut indices = Vec::with_capacity(index_count);
    for _ in 0..index_count {
        indices.push(r.read_u16()? as u32);
    }

    // UsedBones (active bone indices): TArray<int16>.
    let used_count = read_count(r)?;
    r.skip((used_count * 2) as u64)?;

    // Chunks + Size (f80) + NumVertices.
    let chunk_count = read_count(r)?;
    let mut chunks = Vec::with_capacity(chunk_count);
    for _ in 0..chunk_count {
        chunks.push(read_chunk(r)?);
    }
    let _f80 = r.read_i32()?;
    let _num_vertices = r.read_i32()?;

    // f24 (required bones): TArray<byte>.
    let f24 = read_count(r)?;
    r.skip(f24 as u64)?;

    // BulkData: FWordBulkData (TArray<uint16>) for version < 806.
    let bulk_count = read_count(r)?;
    r.skip((bulk_count * 2) as u64)?;

    // Lod.NumUVSets (serialized since version 709). The GPU skin buffer below
    // serializes its own copy of the count too.
    if version >= 709 {
        let _lod_uv_sets = r.read_i32()?;
    }

    // GPU skin vertex buffer.
    let vertices = read_gpu_skin(r)?;

    // Vertex colors (version >= 710, only when the mesh has them).
    if version >= 710 && has_vertex_colors {
        let color_count = read_count(r)?;
        r.skip((color_count * 4) as u64)?; // FColor = 4 bytes
    }

    // Extra vertex influences (version >= 534).
    if version >= 534 {
        skip_extra_vertex_influences(r)?;
    }

    Ok(LodModel {
        sections,
        indices,
        chunks,
        vertices,
    })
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
    let mut bones = Vec::with_capacity(bone_count);
    for _ in 0..bone_count {
        bones.push(r.read_i16()?);
    }

    let (num_rigid_verts, num_soft_verts) = if r.version >= 333 {
        (r.read_i32()?, r.read_i32()?)
    } else {
        (rigid as i32, soft as i32)
    };
    let _max_influences = if r.version >= 362 {
        r.read_i32()?
    } else {
        4
    };

    Ok(RawChunk {
        first_vertex,
        num_rigid_verts,
        num_soft_verts,
        bones,
    })
}

/// Skip one `FRigidVertex3` (soft = false) or `FSoftVertex3` (soft = true).
fn skip_vertices(r: &mut PkgReader<'_>, count: usize, soft: bool) -> Result<()> {
    let num_uv = if r.version >= 709 { 4 } else { 1 };
    for _ in 0..count {
        let _pos = r.read_fvector()?; // 12 bytes
        r.skip(12)?; // Normal[3]: three FPackedNormal (uint32)
        r.skip((num_uv * 8) as u64)?; // FMeshUVFloat per set (2 x f32)
        if r.version >= 710 {
            let _color = r.read_i32()?;
        }
        if soft {
            r.skip(4)?; // BoneIndex[4]
            r.skip(4)?; // BoneWeight[4]
        } else {
            r.skip(1)?; // single BoneIndex
        }
    }
    Ok(())
}

/// Read the GPU skin vertex buffer (`FSkeletalMeshVertexBuffer3`), full
/// precision float-UV path (`FGPUVert3Float`). Packed/half precision console
/// layouts are not implemented yet.
fn read_gpu_skin(r: &mut PkgReader<'_>) -> Result<Vec<LodVertex>> {
    let version = r.version;
    // The pre-592 layout serializes the position before the influence data and
    // stores three packed normals; the >= 592 layout (position after, two
    // normals) is what this function implements.
    if version < 592 {
        return Err(ParseError::Unsupported(format!(
            "UE3 GPU skin vertex format for package version {version} (< 592) is not implemented yet"
        )));
    }

    // The GPU skin buffer serializes its own NumUVSets (>= 709), then the
    // precision flags and (>= 592) the packed-position origin/extent.
    let num_uv_sets = if version >= 709 { r.read_i32()? } else { 1 };
    if num_uv_sets < 1 || num_uv_sets > 8 {
        return Err(ParseError::InvalidData {
            offset: r.pos(),
            message: format!("implausible UE3 GPU UV set count {num_uv_sets}"),
        });
    }
    let full_precision = r.read_i32()? != 0;
    let mut packed_position = false;
    if version >= 592 {
        packed_position = r.read_i32()? != 0;
        let _mesh_extension = r.read_fvector()?;
        let _mesh_origin = r.read_fvector()?;
    }
    if !full_precision || packed_position {
        return Err(ParseError::Unsupported(
            "UE3 half-precision or packed-position GPU skin vertices are not implemented yet".to_string(),
        ));
    }

    let count = read_count(r)?;
    let mut vertices = Vec::with_capacity(count);
    for _ in 0..count {
        // FGPUVert3Common::Serialize (version >= 494 drops the binormal).
        let tangent = r.read_u32()?; // Normal[0]
        let normal = r.read_u32()?; // Normal[2]
        let mut bone_indices = [0u8; 4];
        let mut bone_weights = [0u8; 4];
        for b in &mut bone_indices {
            *b = r.read_u8()?;
        }
        for w in &mut bone_weights {
            *w = r.read_u8()?;
        }
        // Position follows the common data at version >= 592.
        let pos = r.read_fvector()?;
        // UV sets (FGPUVert3Float stores float UVs).
        let mut uv = [0.0f32; 2];
        for i in 0..num_uv_sets as usize {
            let u = r.read_f32()?;
            let v = r.read_f32()?;
            if i == 0 {
                uv = [u, v];
            }
        }

        let mut influences = Vec::with_capacity(4);
        for i in 0..4 {
            if bone_weights[i] != 0 {
                influences.push((bone_indices[i], bone_weights[i]));
            }
        }
        vertices.push(LodVertex {
            position: [pos.x, pos.y, pos.z],
            normal: unpack_normal(normal),
            uv,
            influences,
        });
        let _ = tangent;
    }
    Ok(vertices)
}

/// `FPackedNormal`: `x = (b0 / 127.5) - 1`, etc.
fn unpack_normal(data: u32) -> [f32; 3] {
    [
        ((data & 0xFF) as f32) / 127.5 - 1.0,
        (((data >> 8) & 0xFF) as f32) / 127.5 - 1.0,
        (((data >> 16) & 0xFF) as f32) / 127.5 - 1.0,
    ]
}

/// `FSkeletalMeshVertexInfluences` (version >= 534). All fields are
/// read-and-dropped; the GPU skin weights already carry the final influences.
fn skip_extra_vertex_influences(r: &mut PkgReader<'_>) -> Result<()> {
    // Influences: TArray<FVertexInfluence { int Weights; int Boned; }>.
    let inf_count = read_count(r)?;
    r.skip((inf_count * 8) as u64)?;

    // VertexInfluenceMapping (old layout for versions 609..807): a TArray of
    // { int f0; int f4; TArray<uint16> f8; }.
    if r.version >= 609 {
        let map_count = read_count(r)?;
        for _ in 0..map_count {
            r.skip(8)?; // f0 + f4
            let inner = read_count(r)?;
            r.skip((inner * 2) as u64)?;
        }
    }

    // Sections + Chunks (same structs as the main tables), version >= 700.
    if r.version >= 700 {
        let sec_count = read_count(r)?;
        for _ in 0..sec_count {
            let _ = read_section(r)?;
        }
        let chunk_count = read_count(r)?;
        for _ in 0..chunk_count {
            let _ = read_chunk(r)?;
        }
    }
    if r.version >= 708 {
        let count = read_count(r)?;
        r.skip(count as u64)?; // RequiredBones: TArray<byte>
    }
    if r.version >= 715 {
        let _usage = r.read_u8()?;
    }
    Ok(())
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
        let start = chunk.first_vertex.max(0) as usize;
        let end =
            (chunk.first_vertex + chunk.num_rigid_verts + chunk.num_soft_verts).max(0) as usize;
        for v in start..end {
            if v < chunk_for_vertex.len() {
                chunk_for_vertex[v] = i as i32;
            }
        }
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
            let skeleton_bone = match bone_map {
                Some(chunk) => chunk
                    .bones
                    .get(local_bone as usize)
                    .copied()
                    .map(|b| b as i32)
                    .unwrap_or(local_bone as i32),
                None => local_bone as i32,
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
    for section in &lod.sections {
        let start = section.first_index.max(0) as usize;
        let count = (section.num_triangles * 3).max(0) as usize;
        let end = (start + count).min(lod.indices.len());
        let slot = by_material
            .entry(section.material_index as i32)
            .or_insert_with(|| {
                order.push(section.material_index as i32);
                Vec::new()
            });
        slot.extend_from_slice(&lod.indices[start..end]);
    }

    let mut indices = Vec::new();
    for mat in order {
        let run = by_material.remove(&mat).unwrap_or_default();
        let first = indices.len() as u32;
        let count = run.len() as u32;
        indices.extend(run);
        mesh.sections.push(IrMeshSection {
            material_index: mat,
            first_index: first,
            index_count: count,
        });
    }
    mesh.indices = indices;

    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn read_count(r: &mut PkgReader<'_>) -> Result<usize> {
    let count = r.read_i32()?;
    checked_count(count)
}

fn checked_count(count: i32) -> Result<usize> {
    if count < 0 || count > 100_000_000 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("implausible UE3 array count {count}"),
        });
    }
    Ok(count as usize)
}
