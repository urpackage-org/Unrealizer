// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Cooked UE4/UE5 `SkeletalMesh`: reference skeleton, material slots and
//! LOD0 with skin weights (CUE4Parse `USkeletalMesh.cs`,
//! `FStaticLODModel.cs`, `FSkelMeshSection.cs`, `FSkinWeightVertexBuffer.cs`).
//!
//! Three cooked layouts: UE4.13–4.18 keep the editor-shaped LOD model,
//! UE4.19–4.23 the first render-data form, UE4.24+ the current one with
//! optional streaming to `.ubulk`.

use super::bulk::{read_bulk, BulkFiles};
use super::props::{skip_object_guid, Ctx, Prop};
use super::static_mesh::{
    bulk_array, count, f32_at, half, packed_normal, read_positions, read_static_vertices,
};
use crate::assets::common::export_class_name;
use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};
use crate::ir::{
    IrBone, IrInfluence, IrMeshMaterial, IrMeshSection, IrMorphTarget, IrSkeletalMesh, IrSkeleton,
    IrVertex,
};
use crate::package::primitives::read_fstring_fixed;
use crate::package::{ExportEntry, Package};

/// `VER_UE4_STORE_BONE_EXPORT_NAMES`.
const VER_STORE_BONE_EXPORT_NAMES: i32 = 370;

/// `FSkeletalMeshCustomVersion` the engine shipped with (`D78A4A00-E858-4697-BAA8-19B5487D46B4`).
fn skel_ver(ctx: &Ctx) -> u8 {
    if let Some(cv) = ctx.custom_version(0xD78A4A00, 0xE8584697, 0xBAA819B5, 0x487D46B4) {
        return cv.clamp(0, 255) as u8;
    }
    if ctx.ver.is_ut4() {
        return 5;
    }
    let v = |a, b| ctx.at_least(a, b);
    if v(4, 26) {
        18
    } else if v(4, 23) {
        16
    } else if v(4, 19) {
        15
    } else if v(4, 18) {
        10
    } else if v(4, 16) {
        9
    } else if v(4, 15) {
        7
    } else if v(4, 14) {
        5
    } else if v(4, 13) {
        4
    } else {
        0
    }
}

struct Section {
    material: i32,
    first_index: u32,
    tris: u32,
    base_vertex: u32,
    vertices: u32,
    bone_map: Vec<u16>,
}

struct Lod {
    sections: Vec<Section>,
    indices: Vec<u32>,
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    /// Per vertex: (section-local bone, weight 0..1).
    weights: Vec<Vec<(u16, f32)>>,
}

pub fn read_skeletal_mesh(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    ubulk: Option<&[u8]>,
) -> Result<IrSkeletalMesh> {
    let ctx = Ctx::new(pkg)?;
    let mut r = BinaryReader::new(data);
    r.seek(export.serial_offset as u64);
    ctx.read_object_props(&mut r, "SkeletalMesh")?;
    skip_object_guid(&mut r)?;

    r.skip(2)?; // FStripDataFlags
    r.skip(if ctx.lwc() { 7 * 8 } else { 7 * 4 })?; // ImportedBounds
    let materials = read_materials(&mut r, &ctx)?;

    let mut mesh = IrSkeletalMesh::new(export.object_name.clone());
    read_ref_skeleton_into(&mut r, &ctx, &mut mesh.skeleton)?;

    let sv = skel_ver(&ctx);
    let files = BulkFiles {
        data,
        ubulk,
        start: pkg.header.bulk_data_start_offset,
        ue4: ctx.ue4,
    };
    let lod = if sv < 12 {
        let lod_pos = r.position();
        let n = r.read_i32()?;
        if count(&r, n, 8)? == 0 {
            return Err(ParseError::Unsupported(
                "this SkeletalMesh has no LODs".into(),
            ));
        }
        match read_lod_presplit(&mut r, &ctx, sv, &files) {
            Ok(lod) => lod,
            Err(err) if sv == 9 && !ctx.ver.is_ut4() => {
                r.seek(lod_pos);
                let n2 = r.read_i32()?;
                if count(&r, n2, 8)? == 0 {
                    return Err(err);
                }
                read_lod_presplit(&mut r, &ctx, 5, &files).map_err(|_| err)?
            }
            Err(err) => return Err(err),
        }
    } else {
        let cooked = r.read_bool32()?;
        let n = r.read_i32()?;
        if !cooked || count(&r, n, 8)? == 0 {
            return Err(ParseError::Unsupported(
                "this SkeletalMesh has no cooked render data".into(),
            ));
        }
        if ctx.at_least(4, 24) {
            read_lod_render(&mut r, &ctx, &files)?
        } else {
            read_lod_render_legacy(&mut r, &ctx)?
        }
    };
    build(&mut mesh, lod, materials)?;
    mesh.morph_targets = read_morph_targets(pkg, export, data, &ctx, mesh.vertices.len());
    Ok(mesh)
}

/// The mesh's `UMorphTarget` exports (LOD0): after the tagged properties
/// come strip flags and `MorphLODModels`, each a `TArray<FMorphTargetDelta>`
/// (position delta, tangent-Z delta, render vertex index) plus
/// `NumBaseMeshVerts`. A target that does not fit this layout or this mesh
/// is left out.
fn read_morph_targets(
    pkg: &Package,
    mesh_export: &ExportEntry,
    data: &[u8],
    ctx: &Ctx,
    vertex_count: usize,
) -> Vec<IrMorphTarget> {
    let Some(mesh_ref) = pkg
        .exports
        .iter()
        .position(|e| std::ptr::eq(e, mesh_export))
        .map(|i| i as i32 + 1)
    else {
        return Vec::new();
    };
    // Tangent-Z delta: a packed normal before file version 348, then an FVector.
    let delta_size = if ctx.ue4 >= 348 { 28 } else { 20 };
    let mut out = Vec::new();
    for e in &pkg.exports {
        if export_class_name(pkg, e) != "MorphTarget" {
            continue;
        }
        let read = || -> Result<Option<IrMorphTarget>> {
            let end = (e.serial_offset as usize).saturating_add(e.serial_size.max(0) as usize);
            let mut r = BinaryReader::new(data.get(..end).unwrap_or(data));
            r.seek(e.serial_offset as u64);
            let props = ctx.read_object_props(&mut r, "MorphTarget")?;
            if props.get("BaseSkelMesh").and_then(Prop::as_object) != Some(mesh_ref) {
                return Ok(None);
            }
            skip_object_guid(&mut r)?;
            let strip = r.read_bytes(2)?;
            if strip[0] & 2 != 0 || r.read_i32()? < 1 {
                return Ok(None);
            }
            let n = r.read_i32()?;
            let n = count(&r, n, delta_size)?;
            let mut target = IrMorphTarget::new(e.object_name.clone());
            target.position_deltas = vec![[0.0; 3]; vertex_count];
            for _ in 0..n {
                let d = [r.read_f32()?, r.read_f32()?, r.read_f32()?];
                r.skip(delta_size - 16)?;
                let Some(slot) = target.position_deltas.get_mut(r.read_u32()? as usize) else {
                    return Ok(None);
                };
                *slot = d;
            }
            Ok((n > 0).then_some(target))
        };
        if let Ok(Some(target)) = read() {
            out.push(target);
        }
    }
    out
}

fn read_materials(r: &mut BinaryReader, ctx: &Ctx) -> Result<Vec<i32>> {
    let n = r.read_i32()?;
    let mut out = Vec::new();
    for _ in 0..count(r, n, 4)? {
        out.push(r.read_i32()?);
        if ctx.at_least(4, 14) {
            r.skip(8)?; // MaterialSlotName
            if ctx.at_least(4, 22) && r.read_bool32()? {
                r.skip(8)?; // ImportedMaterialSlotName
            }
        } else {
            r.skip(4)?; // bEnableShadowCasting
            if ctx.at_least(4, 12) {
                r.skip(4)?; // bRecomputeTangent
            }
        }
        if ctx.at_least(4, 14) {
            r.skip(24)?; // FMeshUVChannelInfo
        }
        if ctx.at_least(5, 6) {
            r.skip(4)?; // OverlayMaterialInterface
        }
    }
    Ok(out)
}

pub(crate) fn read_ref_skeleton_into(
    r: &mut BinaryReader,
    ctx: &Ctx,
    skeleton: &mut IrSkeleton,
) -> Result<()> {
    let n = r.read_i32()?;
    let n = count(r, n, 12)?;
    let mut bones = Vec::with_capacity(n);
    for _ in 0..n {
        let name = ctx.name(r)?;
        let parent = r.read_i32()?;
        if ctx.ue4 < 310 {
            r.skip(4)?; // FColor before VER_UE4_REFERENCE_SKELETON_REFACTOR
        }
        if ctx.ue4 >= VER_STORE_BONE_EXPORT_NAMES && ctx.editor_data() {
            read_fstring_fixed(r)?; // ExportName (editor packages only)
        }
        bones.push(IrBone::new(name, parent));
    }
    let poses = r.read_i32()?;
    if poses as usize != n {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("{poses} bind poses for {n} bones"),
        });
    }
    for (i, b) in bones.iter_mut().enumerate() {
        let q = [ctx.real(r)?, ctx.real(r)?, ctx.real(r)?, ctx.real(r)?].map(|v| v as f32);
        let t = ctx.vector(r)?.map(|v| v as f32);
        let s = ctx.vector(r)?.map(|v| v as f32);
        // The IR keeps the UE1-3 (PSK) convention: child rotations conjugated.
        b.bind_rotation = if i == 0 {
            q
        } else {
            [-q[0], -q[1], -q[2], q[3]]
        };
        b.bind_translation = t;
        b.bind_scale = s;
    }
    if ctx.ue4 >= 310 {
        let m = r.read_i32()?;
        r.skip(count(r, m, 12)? * 12)?; // FinalNameToIndexMap
    }
    if let Some(root) = bones.first_mut() {
        root.parent = -1;
    }
    for b in bones {
        skeleton.add_bone(b);
    }
    Ok(())
}

/// `FMultisizeIndexContainer`.
fn read_multisize_indices(r: &mut BinaryReader, ctx: &Ctx) -> Result<Vec<u32>> {
    if ctx.ue4 < 283 {
        r.skip(4)?; // bOldNeedCPUAccess (< VER_UE4_KEEP_SKEL_MESH_INDEX_DATA)
    }
    let size = r.read_u8()?;
    let (_, _, bytes) = bulk_array(r)?;
    Ok(if size == 4 {
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| u32::from_le_bytes(c))
            .collect()
    } else {
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c) as u32)
            .collect()
    })
}

fn skip_i16_array(r: &mut BinaryReader) -> Result<()> {
    let n = r.read_i32()?;
    r.skip(count(r, n, 2)? * 2)
}

fn read_bone_map(r: &mut BinaryReader) -> Result<Vec<u16>> {
    let n = r.read_i32()?;
    let n = count(r, n, 2)?;
    (0..n).map(|_| r.read_u16()).collect()
}

/// `TArray` of fixed-size elements.
fn skip_fixed_array(r: &mut BinaryReader, elem: usize) -> Result<()> {
    let n = r.read_i32()?;
    r.skip(count(r, n, elem)? * elem)
}

// ------------------------------------------------------------ UE4.13-4.18

fn read_lod_presplit<'a>(
    r: &mut BinaryReader<'a>,
    ctx: &Ctx,
    sv: u8,
    files: &BulkFiles<'a>,
) -> Result<Lod> {
    let strip = r.read_bytes(2)?;
    if strip[0] & 2 != 0 {
        return Err(ParseError::Unsupported(
            "LOD0 of this SkeletalMesh is stripped".into(),
        ));
    }
    if sv >= 1 && strip[0] & 1 == 0 && ctx.editor_data() {
        return Err(ParseError::Unsupported(
            "uncooked UE4.13+ SkeletalMesh editor LOD data is not supported".into(),
        ));
    }
    let n = r.read_i32()?;
    let mut section_chunks: Vec<i16> = Vec::new();
    let mut sections = Vec::new();
    for _ in 0..count(r, n, 12)? {
        r.skip(2)?; // FStripDataFlags
        let material = r.read_i16()? as i32;
        let chunk_index = if sv < 1 { r.read_i16()? } else { -1 };
        let first_index = r.read_i32()?.max(0) as u32;
        let tris = r.read_i32()?.max(0) as u32;
        r.skip(1)?; // TriangleSorting
        if sv < 15 {
            r.skip(4)?; // bLegacyClothingSection / bDisabled
        }
        if sv < 14 {
            r.skip(2)?; // CorrespondClothSectionIndex
        }
        r.skip(1)?; // bEnableClothLOD
        if ctx.at_least(4, 12) {
            r.skip(4)?; // bRecomputeTangent
        }
        if ctx.at_least(4, 14) {
            r.skip(4)?; // bCastShadow
        }
        if sv < 1 {
            section_chunks.push(chunk_index);
            sections.push(Section {
                material,
                first_index,
                tris,
                base_vertex: 0,
                vertices: 0,
                bone_map: Vec::new(),
            });
            continue;
        }
        let base_vertex = r.read_u32()?;
        let bone_map = read_bone_map(r)?;
        let vertices = if sv >= 4 {
            r.read_i32()?.max(0) as u32 // SaveNumVertices
        } else {
            0
        };
        let combined_verts = if sv < 2 {
            let rigid = r.read_i32()?.max(0) as u32;
            let soft = r.read_i32()?.max(0) as u32;
            rigid.saturating_add(soft)
        } else {
            vertices
        };
        let vertices = if sv >= 4 { vertices } else { combined_verts };
        r.skip(4)?; // MaxBoneInfluences
        skip_fixed_array(r, 64)?; // ClothMappingData
        if sv < 14 {
            skip_fixed_array(r, 12)?; // PhysicalMeshVertices
            skip_fixed_array(r, 12)?; // PhysicalMeshNormals
        }
        r.skip(2)?; // CorrespondClothAssetIndex
        r.skip(if sv < 8 { 2 } else { 20 })?; // ClothingData
        sections.push(Section {
            material,
            first_index,
            tris,
            base_vertex,
            vertices,
            bone_map,
        });
    }
    let indices = read_multisize_indices(r, ctx)?;
    skip_i16_array(r)?; // ActiveBoneIndices
    if sv < 1 {
        let chunk_count = r.read_i32()?;
        let chunk_n = count(r, chunk_count, 8)?;
        let mut chunks = Vec::with_capacity(chunk_n);
        for _ in 0..chunk_n {
            let cstrip = r.read_bytes(2)?;
            let base_vertex = if cstrip[0] & 2 == 0 { r.read_u32()? } else { 0 };
            if cstrip[0] & 1 == 0 {
                // Editor-only FRigidVertex / FSoftVertex copies of the render
                // vertices below: position, 3 packed normals, 4 UVs, colour,
                // then 1 bone (rigid) or 8 bones + 8 weights (soft).
                skip_fixed_array(r, 61)?;
                skip_fixed_array(r, 76)?;
            }
            let bone_map = read_bone_map(r)?;
            let rigid = r.read_i32()?.max(0) as u32;
            let soft = r.read_i32()?.max(0) as u32;
            let _max_infl = r.read_i32()?;
            if ctx.ue4 >= 254 {
                skip_fixed_array(r, 64)?; // ClothMappingData
                skip_fixed_array(r, 12)?; // PhysicalMeshVertices
                skip_fixed_array(r, 12)?; // PhysicalMeshNormals
                r.skip(4)?; // CorrespondClothAssetIndex + ClothAssetSubmeshIndex
            }
            chunks.push((base_vertex, rigid.saturating_add(soft), bone_map));
        }
        for (sec, ci) in sections.iter_mut().zip(section_chunks) {
            if let Some((bv, vc, bm)) = usize::try_from(ci).ok().and_then(|i| chunks.get(i)) {
                sec.base_vertex = *bv;
                sec.vertices = *vc;
                sec.bone_map = bm.clone();
            }
        }
    }
    r.skip(4)?; // Size
    let num_vertices = r.read_i32()?.max(0) as usize;
    skip_i16_array(r)?; // RequiredBones
    if strip[0] & 1 == 0 && ctx.editor_data() {
        read_bulk(r, files)?; // RawPointIndices (editor only)
    }
    skip_fixed_array(r, 4)?; // MeshToImportVertexMap
    r.skip(4)?; // MaxImportVertex
    r.skip(4)?; // NumTexCoords

    // FSkeletalMeshVertexBuffer
    r.skip(2)?;
    let uv_sets = r.read_i32()?.max(1) as usize;
    let full_uvs = r.read_bool32()?;
    let extra = if ctx.ue4 >= 334 && sv < 7 {
        r.read_bool32()?
    } else {
        false
    };
    r.skip(24)?; // MeshExtension, MeshOrigin
    let infl = if extra { 8 } else { 4 };
    let inline_weights = sv < 7;
    let (size, n, bytes) = bulk_array(r)?;
    let uv_size = if full_uvs { 8 } else { 4 };
    let expect = 8 + if inline_weights { infl * 2 } else { 0 } + 12 + uv_size * uv_sets;
    if size != expect || n != num_vertices {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!(
                "skeletal vertices: {n} x {size} bytes, expected {num_vertices} x {expect}"
            ),
        });
    }
    let mut lod = Lod {
        sections,
        indices,
        positions: Vec::with_capacity(n),
        normals: Vec::with_capacity(n),
        uvs: Vec::with_capacity(n),
        weights: Vec::with_capacity(n),
    };
    for i in 0..n {
        let v = &bytes[i * size..(i + 1) * size];
        lod.normals
            .push(packed_normal(&v[4..8], false, ctx.at_least(4, 20)));
        let mut o = 8;
        if inline_weights {
            lod.weights
                .push(weights_u8(&v[o..o + infl], &v[o + infl..o + 2 * infl]));
            o += infl * 2;
        }
        lod.positions
            .push([f32_at(v, o), f32_at(v, o + 4), f32_at(v, o + 8)]);
        o += 12;
        lod.uvs.push(if full_uvs {
            [f32_at(v, o), f32_at(v, o + 4)]
        } else {
            [
                half(u16::from_le_bytes([v[o], v[o + 1]])),
                half(u16::from_le_bytes([v[o + 2], v[o + 3]])),
            ]
        });
    }
    if !inline_weights {
        lod.weights = read_skin_weights(r, ctx)?;
    }
    Ok(lod)
}

fn weights_u8(bones: &[u8], weights: &[u8]) -> Vec<(u16, f32)> {
    bones
        .iter()
        .zip(weights)
        .filter(|(_, &w)| w > 0)
        .map(|(&b, &w)| (b as u16, w as f32 / 255.0))
        .collect()
}

// ------------------------------------------------------------ UE4.19+

fn read_render_section(r: &mut BinaryReader, ctx: &Ctx) -> Result<Section> {
    let strip = r.read_bytes(2)?;
    let class_strip = strip[1];
    let material = r.read_i16()? as i32;
    let first_index = r.read_i32()?.max(0) as u32;
    let tris = r.read_i32()?.max(0) as u32;
    r.skip(4)?; // bRecomputeTangent
    if ctx.at_least(4, 26) {
        r.skip(1)?; // RecomputeTangentsVertexMaskChannel
    }
    r.skip(4)?; // bCastShadow
    if ctx.at_least(5, 0) {
        r.skip(4)?; // bVisibleInRayTracing
    }
    let base_vertex = r.read_u32()?;
    if ctx.at_least(5, 0) {
        let n = r.read_i32()?;
        for _ in 0..count(r, n, 4)? {
            skip_fixed_array(r, 64)?;
        }
    } else {
        skip_fixed_array(r, 64)?; // ClothMappingData
    }
    let bone_map = read_bone_map(r)?;
    let vertices = r.read_i32()?.max(0) as u32;
    r.skip(4)?; // MaxBoneInfluences
    r.skip(2)?; // CorrespondClothAssetIndex
    r.skip(20)?; // ClothingData
    if !ctx.at_least(4, 23) || class_strip & 1 == 0 {
        skip_fixed_array(r, 4)?; // DupVertData
        skip_fixed_array(r, 8)?; // DupVertIndexData
    }
    r.skip(4)?; // bDisabled (4.19+)
    Ok(Section {
        material,
        first_index,
        tris,
        base_vertex,
        vertices,
        bone_map,
    })
}

fn read_sections(r: &mut BinaryReader, ctx: &Ctx) -> Result<Vec<Section>> {
    let n = r.read_i32()?;
    (0..count(r, n, 40)?)
        .map(|_| read_render_section(r, ctx))
        .collect()
}

/// Positions, tangents/UVs and skin weights (shared by both render forms).
fn read_vertex_buffers(
    r: &mut BinaryReader,
    ctx: &Ctx,
    sections: Vec<Section>,
    indices: Vec<u32>,
) -> Result<Lod> {
    let positions = read_positions(r)?;
    let (normals, uvs) = read_static_vertices(r, ctx)?;
    let weights = read_skin_weights(r, ctx)?;
    Ok(Lod {
        sections,
        indices,
        positions,
        normals,
        uvs,
        weights,
    })
}

fn read_lod_render_legacy(r: &mut BinaryReader, ctx: &Ctx) -> Result<Lod> {
    let strip = r.read_bytes(2)?;
    let sections = read_sections(r, ctx)?;
    let indices = read_multisize_indices(r, ctx)?;
    skip_i16_array(r)?; // ActiveBoneIndices
    skip_i16_array(r)?; // RequiredBones
    if strip[0] & 2 != 0 || strip[1] & 2 != 0 {
        return Err(ParseError::Unsupported(
            "LOD0 of this SkeletalMesh is stripped".into(),
        ));
    }
    read_vertex_buffers(r, ctx, sections, indices)
}

fn read_lod_render<'a>(r: &mut BinaryReader<'a>, ctx: &Ctx, files: &BulkFiles<'a>) -> Result<Lod> {
    let strip = r.read_bytes(2)?;
    let cooked_out = r.read_bool32()?;
    let inlined = r.read_bool32()?;
    skip_i16_array(r)?; // RequiredBones
    if strip[0] & 2 != 0 || cooked_out {
        return Err(ParseError::Unsupported(
            "LOD0 of this SkeletalMesh is cooked out".into(),
        ));
    }
    let sections = read_sections(r, ctx)?;
    skip_i16_array(r)?; // ActiveBoneIndices
    r.skip(4)?; // BuffersSize
    let streamed = |r: &mut BinaryReader, sections| -> Result<Lod> {
        r.skip(2)?; // FStripDataFlags
        let indices = read_multisize_indices(r, ctx)?;
        read_vertex_buffers(r, ctx, sections, indices)
    };
    if inlined && !ctx.at_least(5, 8) {
        return streamed(r, sections);
    }
    match read_bulk(r, files)? {
        Some(bytes) => streamed(&mut BinaryReader::new(bytes), sections),
        None => Err(ParseError::Unsupported(
            "LOD0 of this SkeletalMesh is streamed: it needs the package's .ubulk".into(),
        )),
    }
}

/// `FSkinWeightVertexBuffer` -> per-vertex (local bone, weight).
fn read_skin_weights(r: &mut BinaryReader, ctx: &Ctx) -> Result<Vec<Vec<(u16, f32)>>> {
    let strip = r.read_bytes(2)?;
    let stripped = strip[0] & 2 != 0;
    let new_format = ctx.at_least(4, 25);
    let (variable, max_infl, vertices, bone16, weight16);
    if !ctx.at_least(4, 24) {
        let extra = r.read_bool32()?;
        vertices = r.read_u32()? as usize;
        (variable, max_infl, bone16, weight16) = (false, if extra { 8 } else { 4 }, false, false);
    } else if !new_format {
        let extra = r.read_bool32()?;
        r.skip(4)?; // Stride
        vertices = r.read_u32()? as usize;
        (variable, max_infl, bone16, weight16) = (false, if extra { 8 } else { 4 }, false, false);
    } else {
        variable = r.read_bool32()?;
        max_infl = r.read_u32()? as usize;
        r.skip(4)?; // NumBones
        vertices = r.read_u32()? as usize;
        bone16 = r.read_bool32()?;
        weight16 = ctx.at_least(5, 2) && r.read_bool32()?;
    }
    if stripped {
        return Ok(Vec::new());
    }
    let (_, n, bytes) = bulk_array(r)?;
    let (bytes, lookup) = if new_format {
        let lstrip = r.read_bytes(2)?;
        r.skip(4)?; // NumVertices
        let lookup = if lstrip[0] & 2 == 0 {
            let (_, _, l) = bulk_array(r)?;
            l.as_chunks::<4>()
                .0
                .iter()
                .map(|&c| u32::from_le_bytes(c))
                .collect()
        } else {
            Vec::new()
        };
        (bytes, lookup)
    } else {
        let _ = n;
        (bytes, Vec::new())
    };
    let bsize = if bone16 { 2 } else { 1 };
    let wsize = if weight16 { 2 } else { 1 };
    let read_one = |at: usize, k: usize| -> Option<Vec<(u16, f32)>> {
        let b = bytes.get(at..at + k * bsize)?;
        let w = bytes.get(at + k * bsize..at + k * (bsize + wsize))?;
        Some(
            (0..k)
                .filter_map(|j| {
                    let bone = if bone16 {
                        u16::from_le_bytes([b[j * 2], b[j * 2 + 1]])
                    } else {
                        b[j] as u16
                    };
                    let wt = if weight16 {
                        u16::from_le_bytes([w[j * 2], w[j * 2 + 1]]) as f32 / 65535.0
                    } else {
                        w[j] as f32 / 255.0
                    };
                    (wt > 0.0).then_some((bone, wt))
                })
                .collect(),
        )
    };
    let stride = max_infl
        .checked_mul(bsize + wsize)
        .ok_or_else(|| ParseError::InvalidData {
            offset: r.position(),
            message: "skin weight stride overflow".into(),
        })?;
    if variable {
        if vertices > lookup.len() {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: "skin weight lookup is short".into(),
            });
        }
    } else if vertices > 0 {
        if stride == 0 {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: "skin weights have zero stride for non-empty vertices".into(),
            });
        }
        let need = vertices
            .checked_mul(stride)
            .ok_or_else(|| ParseError::InvalidData {
                offset: r.position(),
                message: "skin weight offset overflow".into(),
            })?;
        if need > bytes.len() {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!(
                    "skin weight buffer ({} bytes) too small for {vertices} vertices",
                    bytes.len()
                ),
            });
        }
    }
    let mut out = Vec::with_capacity(vertices);
    for i in 0..vertices {
        let (at, k) = if variable {
            let l = *lookup.get(i).ok_or(ParseError::InvalidData {
                offset: r.position(),
                message: "skin weight lookup is short".into(),
            })?;
            ((l >> 8) as usize, (l & 0xFF) as usize)
        } else {
            (i * stride, max_infl)
        };
        out.push(read_one(at, k).ok_or(ParseError::InvalidData {
            offset: r.position(),
            message: format!("skin weights end early at vertex {i}"),
        })?);
    }
    Ok(out)
}

// ------------------------------------------------------------ to IR

fn build(mesh: &mut IrSkeletalMesh, lod: Lod, materials: Vec<i32>) -> Result<()> {
    let n = lod.positions.len();
    if n == 0 {
        return Err(ParseError::Unsupported(
            "LOD0 of this SkeletalMesh has no vertices".into(),
        ));
    }
    let bones = mesh.skeleton.bones.len();
    for i in 0..n {
        let mut v = IrVertex::new(
            lod.positions[i],
            lod.uvs.get(i).copied().unwrap_or_default(),
        );
        v.normal = lod.normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
        mesh.add_vertex(v);
    }
    for s in &lod.sections {
        let end = (s.base_vertex as usize)
            .saturating_add(s.vertices as usize)
            .min(n);
        for vi in s.base_vertex as usize..end {
            let Some(w) = lod.weights.get(vi) else {
                continue;
            };
            let total: f32 = w.iter().map(|x| x.1).sum();
            mesh.vertices[vi].influences = w
                .iter()
                .filter_map(|&(local, wt)| {
                    let bone = *s.bone_map.get(local as usize)? as usize;
                    (bone < bones).then_some(IrInfluence {
                        bone: bone as u32,
                        weight: if total > 0.0 { wt / total } else { wt },
                    })
                })
                .collect();
        }
    }
    let ni = lod.indices.len() as u32;
    mesh.indices = lod.indices;
    let mut slots = materials.len();
    for s in &lod.sections {
        let first = s.first_index.min(ni);
        mesh.sections.push(IrMeshSection {
            material_index: s.material,
            first_index: first,
            index_count: s.tris.saturating_mul(3).min(ni - first),
        });
        slots = slots.max(s.material.max(0) as usize + 1);
    }
    mesh.materials = (0..slots)
        .map(|i| IrMeshMaterial {
            texture_ref: materials.get(i).copied().unwrap_or(0),
            skin_index: i as i32,
            ..Default::default()
        })
        .collect();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::ue45::props::Ctx;
    use crate::binary::BinaryWriter;
    use crate::package::ue_version::UeVersion;
    use crate::package::{EngineGeneration, Package, PackageHeader, PACKAGE_FILE_TAG};

    #[test]
    fn read_skin_weights_rejects_zero_stride_and_huge_vertices() {
        let pkg = Package {
            header: PackageHeader {
                tag: PACKAGE_FILE_TAG,
                generation: EngineGeneration::Ue4,
                version: 518,
                licensee_version: 0,
                legacy_file_version: -7,
                file_version_ue4: 518,
                file_version_ue5: 0,
                total_header_size: 0,
                custom_versions: Vec::new(),
                folder_name: String::new(),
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
                unversioned: false,
                soft_object_path_count: 0,
            },
            names: Vec::new(),
            imports: Vec::new(),
            exports: Vec::new(),
            reverse_bytes: false,
            source_dir: None,
        };
        let ctx = Ctx {
            pkg: &pkg,
            ver: UeVersion::from_file_versions(518, 0),
            ue4: 26,
            ue5: 0,
            unversioned_props: false,
            mappings: None,
        };
        let mut w = BinaryWriter::new();
        w.write_bytes(&[0, 0]); // strip flags: not stripped
        w.write_u32(0); // variable = false
        w.write_u32(0); // max_infl = 0 -> stride = 0
        w.write_u32(1); // num_bones
        w.write_u32(u32::MAX); // bogus vertices
        w.write_u32(0); // bone16 = false
                        // weights bulk_array: 0 x 0
        w.write_i32(1);
        w.write_i32(0);
        // lookup strip flags: stripped
        w.write_bytes(&[2, 0]);
        w.write_u32(0);
        let bytes = w.into_bytes();
        let mut r = BinaryReader::new(&bytes);
        assert!(read_skin_weights(&mut r, &ctx).is_err());
    }

    /// UE4.12 package (file version 504) with the given package flags.
    fn ue412_pkg(package_flags: u32) -> Package {
        use crate::package::NameTableEntry;
        let mut pkg = Package::parse(&crate::package::build_minimal_ue1_package()).unwrap();
        pkg.header.generation = EngineGeneration::Ue4;
        pkg.header.version = 504;
        pkg.header.file_version_ue4 = 504;
        pkg.header.legacy_file_version = -6;
        pkg.header.package_flags = package_flags;
        pkg.names = ["None", "Root", "Pelvis"]
            .into_iter()
            .map(|n| NameTableEntry {
                name: n.into(),
                flags: 0,
                non_case_preserving_hash: 0,
                case_preserving_hash: 0,
            })
            .collect();
        pkg
    }

    /// Two-bone reference skeleton; editor packages add each bone's ExportName.
    fn ref_skeleton_bytes(export_names: bool) -> Vec<u8> {
        let mut w = BinaryWriter::new();
        w.write_i32(2);
        for (name, parent, export) in [(1, -1, "Root"), (2, 0, "Pelvis")] {
            w.write_i32(name);
            w.write_i32(0);
            w.write_i32(parent);
            if export_names {
                crate::package::primitives::write_fstring_fixed(&mut w, export);
            }
        }
        w.write_i32(2);
        for _ in 0..2 {
            for v in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 5.0, 1.0, 1.0, 1.0] {
                w.write_f32(v);
            }
        }
        w.write_i32(0); // FinalNameToIndexMap
        w.into_bytes()
    }

    #[test]
    fn ref_skeleton_reads_editor_export_names_only_in_uncooked_packages() {
        for (flags, export_names) in [(0, true), (0x8000_0000, false)] {
            let pkg = ue412_pkg(flags);
            let ctx = Ctx::new(&pkg).unwrap();
            assert_eq!(ctx.editor_data(), export_names);
            let bytes = ref_skeleton_bytes(export_names);
            let mut r = BinaryReader::new(&bytes);
            let mut sk = IrSkeleton::default();
            read_ref_skeleton_into(&mut r, &ctx, &mut sk).unwrap();
            assert_eq!(r.position() as usize, bytes.len());
            let names: Vec<_> = sk.bones.iter().map(|b| b.name.as_str()).collect();
            assert_eq!(names, ["Root", "Pelvis"]);
            assert_eq!(sk.bones[1].parent, 0);
            assert_eq!(sk.bones[1].bind_translation, [0.0, 0.0, 5.0]);
        }
    }
}
