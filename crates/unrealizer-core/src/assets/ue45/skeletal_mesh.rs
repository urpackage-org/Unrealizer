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
use super::props::{skip_class_serialization_control, skip_object_guid, Ctx, Prop};
use super::static_mesh::{
    bulk_array, count, f32_at, half, packed_normal, read_positions, read_static_vertices,
    section_range, validate_vertex_indices,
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
    disabled: bool,
}

struct SoftVertex {
    pos: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
    weights: Vec<(u16, f32)>,
}

struct EditorSection {
    section: Section,
    soft_vertices: Vec<SoftVertex>,
    original_data_section_index: i32,
}

// Custom-version helpers below read the package's FCustomVersion table first;
// when a package omits an entry, the `Ctx` engine-version branches are
// estimated fallbacks aligned with CUE4Parse's version tables.

/// `FEditorObjectVersion` (`E4B068ED-F49442E9-A231DA0B-2E46BB41`).
fn editor_ver(ctx: &Ctx) -> i32 {
    if let Some(cv) = ctx.custom_version(0xE4B068ED, 0xF49442E9, 0xA231DA0B, 0x2E46BB41) {
        return cv;
    }
    if ctx.at_least(4, 26) {
        40
    } else if ctx.at_least(4, 25) {
        37
    } else if ctx.at_least(4, 24) {
        34
    } else if ctx.at_least(4, 14) {
        8
    } else {
        0
    }
}

/// `FCoreObjectVersion` (`375EC13C-06E448FB-B50084F0-262A717E`).
fn core_ver(ctx: &Ctx) -> i32 {
    if let Some(cv) = ctx.custom_version(0x375EC13C, 0x06E448FB, 0xB50084F0, 0x262A717E) {
        return cv;
    }
    if ctx.at_least(4, 22) {
        3
    } else {
        0
    }
}

/// `FRenderingObjectVersion` (`12F88B9F-88754AFC-A67CD90C-383ABD29`).
fn rendering_ver(ctx: &Ctx) -> i32 {
    if let Some(cv) = ctx.custom_version(0x12F88B9F, 0x88754AFC, 0xA67CD90C, 0x383ABD29) {
        return cv;
    }
    if ctx.at_least(4, 20) {
        26
    } else if ctx.at_least(4, 14) {
        10
    } else {
        0
    }
}

/// `FRecomputeTangentCustomVersion` (`5579F886-933A4C1F-83BA087B-6361B92F`).
fn recompute_tangent_ver(ctx: &Ctx) -> i32 {
    if let Some(cv) = ctx.custom_version(0x5579F886, 0x933A4C1F, 0x83BA087B, 0x6361B92F) {
        return cv;
    }
    if ctx.at_least(4, 26) {
        2
    } else if ctx.at_least(4, 12) {
        1
    } else {
        0
    }
}

/// `FAnimObjectVersion` (`AF43A65D-7FD34947-98733E8E-D9C1BB05`).
fn anim_ver(ctx: &Ctx) -> i32 {
    if let Some(cv) = ctx.custom_version(0xAF43A65D, 0x7FD34947, 0x98733E8E, 0xD9C1BB05) {
        return cv;
    }
    if ctx.at_least(4, 25) {
        5
    } else {
        0
    }
}

/// `FOverlappingVerticesCustomVersion` (`612FBE52-DA53400B-910D4F91-9FB1857C`).
fn overlapping_verts_ver(ctx: &Ctx) -> i32 {
    if let Some(cv) = ctx.custom_version(0x612FBE52, 0xDA53400B, 0x910D4F91, 0x9FB1857C) {
        return cv;
    }
    if ctx.at_least(4, 19) {
        1
    } else {
        0
    }
}

/// `FReleaseObjectVersion` (`9C54D522-A8264FBE-94210746-61B482D0`).
fn release_ver(ctx: &Ctx) -> i32 {
    if let Some(cv) = ctx.custom_version(0x9C54D522, 0xA8264FBE, 0x94210746, 0x61B482D0) {
        return cv;
    }
    if ctx.at_least(5, 0) {
        33
    } else if ctx.at_least(4, 19) {
        12
    } else {
        0
    }
}

/// `FFortniteMainBranchObjectVersion` (`601D1886-AC644F84-AA16D3DE-0DEAC7D6`).
fn fortnite_ver(ctx: &Ctx) -> i32 {
    if let Some(cv) = ctx.custom_version(0x601D1886, 0xAC644F84, 0xAA16D3DE, 0x0DEAC7D6) {
        return cv;
    }
    if ctx.at_least(5, 6) {
        218
    } else if ctx.at_least(4, 24) {
        22
    } else if ctx.at_least(4, 22) {
        14
    } else {
        0
    }
}

/// `FUE5MainStreamObjectVersion` (`697DD581-E64F41AB-AA4A51EC-BEB7B628`).
fn ue5_main_ver(ctx: &Ctx) -> i32 {
    if let Some(cv) = ctx.custom_version(0x697DD581, 0xE64F41AB, 0xAA4A51EC, 0xBEB7B628) {
        return cv;
    }
    if ctx.at_least(5, 2) {
        90
    } else if ctx.at_least(5, 0) {
        58
    } else {
        0
    }
}

/// `FUE5ReleaseStreamObjectVersion` (`D89B5E42-24BD4D46-8412ACA8-DF641779`).
fn ue5_release_ver(ctx: &Ctx) -> i32 {
    if let Some(cv) = ctx.custom_version(0xD89B5E42, 0x24BD4D46, 0x8412ACA8, 0xDF641779) {
        return cv;
    }
    if ctx.at_least(5, 1) {
        22
    } else if ctx.at_least(5, 0) {
        15
    } else {
        0
    }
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
    skip_class_serialization_control(&mut r, &ctx)?;
    let props = ctx.read_object_props(&mut r, "SkeletalMesh")?;
    skip_object_guid(&mut r)?;

    let outer_strip = r.read_bytes(2)?; // FStripDataFlags
    r.skip(if ctx.lwc() { 7 * 8 } else { 7 * 4 })?; // ImportedBounds
    let materials = read_materials(&mut r, &ctx)?;

    let mut mesh = IrSkeletalMesh::new(export.object_name.clone());
    mesh.meters_per_uu = crate::ir::METERS_PER_UU_UE45;
    read_ref_skeleton_into(&mut r, &ctx, &mut mesh.skeleton)?;

    let sv = skel_ver(&ctx);
    let files = BulkFiles {
        data,
        ubulk,
        uptnl: None,
        start: pkg.header.bulk_data_start_offset,
        ue4: ctx.ue4,
    };
    let mut lod = if sv < 12 {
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
        let editor_lod = if outer_strip[0] & 1 == 0 {
            read_skeletal_mesh_model_lod0(&mut r, &ctx, sv, &files)?
        } else {
            None
        };
        match editor_lod {
            Some(lod) => lod,
            None => {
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
            }
        }
    };
    if let Some(lod_map) = props
        .get("LODInfo")
        .and_then(|p| p.as_array().first())
        .and_then(Prop::as_struct)
        .and_then(|s| s.get("LODMaterialMap"))
        .map(Prop::as_array)
    {
        if !materials.is_empty() {
            for (j, sec) in lod.sections.iter_mut().enumerate() {
                if let Some(mapped) = lod_map.get(j).and_then(Prop::as_i64) {
                    if mapped >= 0 {
                        let mapped_idx =
                            usize::try_from(mapped).map_err(|_| ParseError::InvalidData {
                                offset: r.position(),
                                message: format!("LODMaterialMap[{j}] = {mapped} is invalid"),
                            })?;
                        if mapped_idx >= materials.len() {
                            return Err(ParseError::InvalidData {
                                offset: r.position(),
                                message: format!(
                                    "LODMaterialMap[{j}] = {mapped_idx} out of bounds for {} materials",
                                    materials.len()
                                ),
                            });
                        }
                        sec.material = mapped_idx as i32;
                    }
                }
            }
        }
    }
    build(&mut mesh, lod, materials, ctx.editor_data())?;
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
            skip_class_serialization_control(&mut r, ctx)?;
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
    let ed_ver = editor_ver(ctx);
    let c_ver = core_ver(ctx);
    let r_ver = rendering_ver(ctx);
    let rt_ver = recompute_tangent_ver(ctx);
    let fn_ver = fortnite_ver(ctx);
    let mut out = Vec::new();
    for _ in 0..count(r, n, 4)? {
        out.push(r.read_i32()?);
        if ed_ver >= 8 {
            r.skip(8)?; // MaterialSlotName
            let has_imported = if c_ver >= 3 {
                r.read_bool32()?
            } else {
                ctx.editor_data()
            };
            if has_imported {
                r.skip(8)?; // ImportedMaterialSlotName
            }
        } else {
            if ctx.ue4 >= 302 {
                r.skip(4)?; // bEnableShadowCasting
            }
            if rt_ver >= 1 {
                r.skip(4)?; // bRecomputeTangent
            }
        }
        if r_ver >= 10 {
            r.skip(24)?; // FMeshUVChannelInfo
        }
        if fn_ver >= 218 {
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
    for b in &mut bones {
        let q = [ctx.real(r)?, ctx.real(r)?, ctx.real(r)?, ctx.real(r)?].map(|v| v as f32);
        let t = ctx.vector(r)?.map(|v| v as f32);
        let s = ctx.vector(r)?.map(|v| v as f32);
        // UE4/5 bind rotations already use Standard IR for every bone.
        b.bind_rotation = q;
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

fn read_u32_array(r: &mut BinaryReader) -> Result<Vec<u32>> {
    let n = r.read_i32()?;
    let n = count(r, n, 4)?;
    (0..n).map(|_| r.read_u32()).collect()
}

/// Influence count per `FSoftSkinVertex` (`FabianFG/CUE4Parse` `FSoftVertex.cs`,
/// `FSkinWeightInfo.cs`, `FAnimObjectVersion.cs`: UE4.25 `GPUSkinPublicDefs.h`
/// raised `MAX_TOTAL_INFLUENCES` from 8 to 12 at `FAnimObjectVersion::UnlimitedBoneInfluences = 5`).
fn soft_vertex_max_influences(ctx: &Ctx) -> usize {
    if anim_ver(ctx) >= 5 {
        12
    } else if ctx.ue4 >= 332 {
        8
    } else {
        4
    }
}

fn read_soft_vertices(r: &mut BinaryReader, ctx: &Ctx) -> Result<Vec<SoftVertex>> {
    let n = r.read_i32()?;
    let high_prec_normals = rendering_ver(ctx) >= 26;
    let max_infl = soft_vertex_max_influences(ctx);
    let bone16 = anim_ver(ctx) >= 4;
    let weight16 = ue5_main_ver(ctx) >= 90;
    let elem_size = 12
        + if high_prec_normals { 40 } else { 12 }
        + 32
        + 4
        + max_infl * ((if bone16 { 2 } else { 1 }) + (if weight16 { 2 } else { 1 }));
    let n = count(r, n, elem_size)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let pos = [r.read_f32()?, r.read_f32()?, r.read_f32()?];
        let normal = if high_prec_normals {
            r.skip(24)?; // TangentX (12B), TangentY (12B)
            let nx = r.read_f32()?;
            let ny = r.read_f32()?;
            let nz = r.read_f32()?;
            r.skip(4)?; // TangentZ.w
            [nx, ny, nz]
        } else {
            r.skip(8)?; // TangentX (4B), TangentY (4B)
            let b = r.read_bytes(4)?;
            packed_normal(b, false, ctx.at_least(4, 20))
        };
        let uv = [r.read_f32()?, r.read_f32()?];
        r.skip(24)?; // UVs[1..4]
        r.skip(4)?; // Color
        let mut bones = [0u16; 12];
        for b in &mut bones[..max_infl] {
            *b = if bone16 {
                r.read_u16()?
            } else {
                r.read_u8()? as u16
            };
        }
        let mut weights = Vec::new();
        for &bone in &bones[..max_infl] {
            let wt = if weight16 {
                r.read_u16()? as f32 / 65535.0
            } else {
                r.read_u8()? as f32 / 255.0
            };
            if wt > 0.0 && wt.is_finite() {
                weights.push((bone, wt));
            }
        }
        out.push(SoftVertex {
            pos,
            normal,
            uv,
            weights,
        });
    }
    Ok(out)
}

fn read_rigid_vertices(r: &mut BinaryReader, ctx: &Ctx) -> Result<Vec<SoftVertex>> {
    let n = r.read_i32()?;
    let high_prec_normals = rendering_ver(ctx) >= 26;
    let elem_size = 12 + if high_prec_normals { 40 } else { 12 } + 32 + 4 + 1;
    let n = count(r, n, elem_size)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let pos = [r.read_f32()?, r.read_f32()?, r.read_f32()?];
        let normal = if high_prec_normals {
            r.skip(24)?;
            let nx = r.read_f32()?;
            let ny = r.read_f32()?;
            let nz = r.read_f32()?;
            r.skip(4)?;
            [nx, ny, nz]
        } else {
            r.skip(8)?;
            let b = r.read_bytes(4)?;
            packed_normal(b, false, ctx.at_least(4, 20))
        };
        let uv = [r.read_f32()?, r.read_f32()?];
        r.skip(24)?; // UVs[1..4]
        r.skip(4)?; // Color
        let bone = r.read_u8()? as u16;
        out.push(SoftVertex {
            pos,
            normal,
            uv,
            weights: vec![(bone, 1.0)],
        });
    }
    Ok(out)
}

fn read_editor_section(
    r: &mut BinaryReader,
    ctx: &Ctx,
    sv: u8,
    sec_idx: usize,
    section_chunks: &mut Vec<i16>,
) -> Result<EditorSection> {
    let sstrip = r.read_bytes(2)?; // FStripDataFlags
    let material = r.read_i16()? as i32;
    let chunk_index = if sv < 1 { r.read_i16()? } else { -1 };
    let (first_index, tris) = if sstrip[0] & 2 == 0 {
        (r.read_i32()?.max(0) as u32, r.read_i32()?.max(0) as u32)
    } else {
        (0, 0)
    };
    if sv < 13 {
        r.skip(1)?; // TriangleSorting
    }
    if ctx.ue4 >= 254 {
        if sv < 15 {
            r.skip(4)?; // bLegacyClothingSection
        }
        if sv < 14 {
            r.skip(2)?; // CorrespondClothSectionIndex
        }
    }
    if ctx.ue4 >= 280 && sv < 18 {
        r.skip(1)?; // bEnableClothLOD_DEPRECATED
    }
    if recompute_tangent_ver(ctx) >= 1 {
        r.skip(4)?; // bRecomputeTangent
    }
    if recompute_tangent_ver(ctx) >= 2 {
        r.skip(1)?; // RecomputeTangentsVertexMaskChannel
    }
    if editor_ver(ctx) >= 8 {
        r.skip(4)?; // bCastShadow
    }
    if ue5_main_ver(ctx) >= 54 {
        r.skip(4)?; // bVisibleInRayTracing
    }
    if sv < 1 {
        section_chunks.push(chunk_index);
        return Ok(EditorSection {
            section: Section {
                material,
                first_index,
                tris,
                base_vertex: 0,
                vertices: 0,
                bone_map: Vec::new(),
                disabled: false,
            },
            soft_vertices: Vec::new(),
            original_data_section_index: sec_idx as i32,
        });
    }
    let base_vertex = if sstrip[0] & 2 == 0 { r.read_u32()? } else { 0 };
    let mut soft_vertices = Vec::new();
    if sstrip[0] & 1 == 0 && ctx.editor_data() {
        if sv < 2 {
            soft_vertices = read_rigid_vertices(r, ctx)?;
        }
        let mut soft = read_soft_vertices(r, ctx)?;
        if soft_vertices.is_empty() {
            soft_vertices = soft;
        } else {
            soft_vertices.append(&mut soft);
        }
    }
    if anim_ver(ctx) >= 4 {
        r.skip(4)?; // bUse16BitBoneIndex
    }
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
    if ue5_release_ver(ctx) >= 15 {
        let lod_bias_cnt = r.read_i32()?;
        for _ in 0..count(r, lod_bias_cnt, 4)? {
            skip_fixed_array(r, 64)?; // ClothMappingDataLODs
        }
    } else {
        skip_fixed_array(r, 64)?; // ClothMappingData
    }
    if sv < 14 {
        skip_fixed_array(r, 12)?; // PhysicalMeshVertices
        skip_fixed_array(r, 12)?; // PhysicalMeshNormals
    }
    r.skip(2)?; // CorrespondClothAssetIndex
    r.skip(if sv < 8 { 2 } else { 20 })?; // ClothingData
    if overlapping_verts_ver(ctx) >= 1 {
        let map_n = r.read_i32()?;
        for _ in 0..count(r, map_n, 8)? {
            r.skip(4)?; // key
            skip_fixed_array(r, 4)?; // value TArray<i32>
        }
    }
    let disabled = if release_ver(ctx) >= 12 {
        r.read_bool32()?
    } else {
        false
    };
    if sv >= 16 {
        r.skip(4)?; // GenerateUpToLodIndex
    }
    let original_data_section_index = if editor_ver(ctx) >= 37 {
        let orig = r.read_i32()?; // OriginalDataSectionIndex
        r.skip(4)?; // ChunkedParentSectionIndex
        orig
    } else {
        sec_idx as i32
    };
    Ok(EditorSection {
        section: Section {
            material,
            first_index,
            tris,
            base_vertex,
            vertices,
            bone_map,
            disabled,
        },
        soft_vertices,
        original_data_section_index,
    })
}

fn read_editor_sections(
    r: &mut BinaryReader,
    ctx: &Ctx,
    sv: u8,
    section_chunks: &mut Vec<i16>,
) -> Result<Vec<EditorSection>> {
    let n = r.read_i32()?;
    let n = count(r, n, 12)?;
    let mut out = Vec::with_capacity(n);
    for sec_idx in 0..n {
        out.push(read_editor_section(r, ctx, sv, sec_idx, section_chunks)?);
    }
    Ok(out)
}

fn assemble_soft_lod(
    editor_sections: &[EditorSection],
    indices: Vec<u32>,
    expected_num_verts: Option<usize>,
    offset: u64,
) -> Result<Lod> {
    const MAX_SOFT_VERTS: usize = 16_777_216;
    let sum_soft: usize = editor_sections.iter().map(|s| s.soft_vertices.len()).sum();
    if sum_soft == 0 {
        return Err(ParseError::Unsupported(
            "LOD0 of this SkeletalMesh has no SoftVertices".into(),
        ));
    }
    if sum_soft > MAX_SOFT_VERTS {
        return Err(ParseError::InvalidData {
            offset,
            message: format!("SoftVertices count {sum_soft} exceeds limit {MAX_SOFT_VERTS}"),
        });
    }
    // Never trust raw NumVertices from the file as an uncapped allocation ceiling:
    // bound any slack to at most sum_soft (2x parsed SoftVertices) and MAX_SOFT_VERTS.
    let max_slack = sum_soft.saturating_mul(2).min(MAX_SOFT_VERTS);
    let max_allowed = match expected_num_verts.filter(|&nv| nv > 0) {
        Some(nv) if nv > max_slack => {
            return Err(ParseError::InvalidData {
                offset,
                message: format!(
                    "SoftVertices NumVertices={nv} exceeds plausible bound {max_slack} (parsed {sum_soft} vertices)"
                ),
            });
        }
        Some(nv) => nv.max(sum_soft),
        None => sum_soft,
    };
    let mut max_end = 0usize;
    for es in editor_sections {
        if es.soft_vertices.is_empty() {
            continue;
        }
        let end = (es.section.base_vertex as usize)
            .checked_add(es.soft_vertices.len())
            .filter(|&e| e <= max_allowed)
            .ok_or_else(|| ParseError::InvalidData {
                offset,
                message: format!(
                    "SoftVertices section base_vertex={} + len={} exceeds vertex count {}",
                    es.section.base_vertex,
                    es.soft_vertices.len(),
                    max_allowed
                ),
            })?;
        max_end = max_end.max(end);
    }
    let total_verts = max_end.max(sum_soft);
    if total_verts > MAX_SOFT_VERTS {
        return Err(ParseError::InvalidData {
            offset,
            message: format!(
                "SoftVertices total_verts={total_verts} exceeds limit {MAX_SOFT_VERTS}"
            ),
        });
    }
    if let Some(&bad_idx) = indices.iter().find(|&&idx| idx as usize >= total_verts) {
        return Err(ParseError::InvalidData {
            offset,
            message: format!(
                "SoftVertices index {bad_idx} out of bounds for {total_verts} vertices"
            ),
        });
    }
    for es in editor_sections {
        if !es.section.disabled && es.section.tris > 0 {
            let need = (es.section.first_index as usize)
                .checked_add((es.section.tris as usize).saturating_mul(3));
            if need.is_none_or(|e| e > indices.len()) {
                return Err(ParseError::InvalidData {
                    offset,
                    message: format!(
                        "SoftVertices section indices ({} + {}*3) exceed {} indices",
                        es.section.first_index,
                        es.section.tris,
                        indices.len()
                    ),
                });
            }
        }
    }

    let mut positions = vec![[0.0f32; 3]; total_verts];
    let mut normals = vec![[0.0f32, 0.0, 1.0]; total_verts];
    let mut uvs = vec![[0.0f32; 2]; total_verts];
    let mut weights: Vec<Vec<(u16, f32)>> = vec![Vec::new(); total_verts];
    let mut sections = Vec::with_capacity(editor_sections.len());

    for es in editor_sections {
        let bv = es.section.base_vertex as usize;
        for (i, sv) in es.soft_vertices.iter().enumerate() {
            if !sv.pos.iter().all(|c| c.is_finite())
                || !sv.normal.iter().all(|c| c.is_finite())
                || !sv.uv.iter().all(|c| c.is_finite())
            {
                return Err(ParseError::InvalidData {
                    offset,
                    message: format!("non-finite SoftVertex attribute at vertex {}", bv + i),
                });
            }
            let vi = bv + i;
            positions[vi] = sv.pos;
            normals[vi] = sv.normal;
            uvs[vi] = sv.uv;
            weights[vi] = sv.weights.clone();
        }
        sections.push(Section {
            material: es.section.material,
            first_index: es.section.first_index,
            tris: es.section.tris,
            base_vertex: es.section.base_vertex,
            vertices: if es.soft_vertices.is_empty() {
                es.section.vertices
            } else {
                es.soft_vertices.len() as u32
            },
            bone_map: es.section.bone_map.clone(),
            disabled: es.section.disabled,
        });
    }

    Ok(Lod {
        sections,
        indices,
        positions,
        normals,
        uvs,
        weights,
    })
}

fn skin_weight_profile_stride(ctx: &Ctx) -> usize {
    let max_infl = soft_vertex_max_influences(ctx);
    let bone16 = anim_ver(ctx) >= 4;
    let weight16 = ue5_main_ver(ctx) >= 90;
    max_infl * ((if bone16 { 2 } else { 1 }) + (if weight16 { 2 } else { 1 }))
}

fn wrap_stripped_lod_tail_err(err: ParseError, stage: &str, pos: u64) -> ParseError {
    match err {
        ParseError::Unsupported(_) => err,
        ParseError::InvalidData { offset, message } => ParseError::InvalidData {
            offset,
            message: format!(
                "skipping stripped LODModels tail ({stage}) before bCooked: {message}"
            ),
        },
        ParseError::UnexpectedEof {
            offset,
            needed,
            available,
        } => ParseError::InvalidData {
            offset,
            message: format!(
                "skipping stripped LODModels tail ({stage}) before bCooked: unexpected EOF (needed {needed}, had {available})"
            ),
        },
        other => ParseError::InvalidData {
            offset: pos,
            message: format!("skipping stripped LODModels tail ({stage}) before bCooked: {other}"),
        },
    }
}

fn read_skeletal_mesh_model_lod0<'a>(
    r: &mut BinaryReader<'a>,
    ctx: &Ctx,
    sv: u8,
    files: &BulkFiles<'a>,
) -> Result<Option<Lod>> {
    let model_editor_stripped = if fortnite_ver(ctx) >= 22 {
        let ms = r.read_bytes(2)?;
        ms[0] & 1 != 0
    } else {
        false
    };
    let lod_count = r.read_i32()?;
    let lod_n = count(r, lod_count, 2)?;
    let ed_ver = editor_ver(ctx);
    let rt_ver = recompute_tangent_ver(ctx);
    let main_ver = ue5_main_ver(ctx);
    let rel5_ver = ue5_release_ver(ctx);
    let fn_ver = fortnite_ver(ctx);

    struct LodModelHead {
        sections: Vec<EditorSection>,
        indices: Vec<u32>,
        num_verts: Option<usize>,
        av_stripped: bool,
        ed_stripped: bool,
    }

    for lod_idx in 0..lod_n {
        let stage_head = format!("lod {lod_idx}/{lod_n}");
        let mut read_lod_head = || -> Result<LodModelHead> {
            let lod_strip = r.read_bytes(2)?;
            let av_stripped = lod_strip[0] & 2 != 0;
            let ed_stripped = lod_strip[0] & 1 != 0;
            let mut section_chunks = Vec::new();
            let mut sections = read_editor_sections(r, ctx, sv, &mut section_chunks)?;
            // Verbatim CUE4Parse `FStaticLODModel.cs` (`FAssetArchive` constructor):
            // `if (av_stripped) { UserSectionsData, Indices, ActiveBoneIndices, ImportedMeshInfos }`
            // `else { if (!ed_stripped) UserSectionsData; if (!ed_stripped) Indices; ActiveBoneIndices; if (!ed_stripped) ImportedMeshInfos; }`
            // Because `sv >= 12` (`SplitModelAndRenderData`) here, both branches simplify
            // identically to `av_stripped || !ed_stripped` for all three fields.
            if ed_ver >= 37 && (av_stripped || !ed_stripped) {
                let map_n = r.read_i32()?;
                for _ in 0..count(r, map_n, 6)? {
                    let key = r.read_i32()?;
                    let ustrip = r.read_bytes(2)?;
                    if ustrip[0] & 1 == 0 {
                        r.skip(4)?; // bRecomputeTangent
                        if rt_ver >= 2 {
                            r.skip(1)?; // RecomputeTangentsVertexMaskChannel
                        }
                        r.skip(4)?; // bCastShadow
                        if main_ver >= 54 {
                            r.skip(4)?; // bVisibleInRayTracing
                        }
                        let udisabled = r.read_bool32()?;
                        r.skip(4)?; // GenerateUpToLodIndex
                        r.skip(2)?; // CorrespondClothAssetIndex
                        r.skip(20)?; // FClothingSectionData
                        if key >= 0 {
                            for sec in &mut sections {
                                if sec.original_data_section_index == key {
                                    sec.section.disabled = udisabled;
                                }
                            }
                        }
                    }
                }
            }
            let indices = if av_stripped || !ed_stripped {
                read_u32_array(r)?
            } else {
                Vec::new()
            };
            skip_i16_array(r)?; // ActiveBoneIndices
            if main_ver >= 58 && (av_stripped || !ed_stripped) {
                skip_fixed_array(r, 16)?; // ImportedMeshInfos
            }
            r.skip(4)?; // Size
            let num_verts = if !av_stripped {
                Some(r.read_i32()?.max(0) as usize)
            } else {
                None
            };
            skip_i16_array(r)?; // RequiredBones
            Ok(LodModelHead {
                sections,
                indices,
                num_verts,
                av_stripped,
                ed_stripped,
            })
        };

        let head = if lod_idx == 0 {
            read_lod_head()?
        } else {
            read_lod_head().map_err(|e| wrap_stripped_lod_tail_err(e, &stage_head, r.position()))?
        };
        let av_stripped = head.av_stripped;
        let ed_stripped = head.ed_stripped;

        if lod_idx == 0 && !av_stripped && head.sections.iter().any(|s| !s.soft_vertices.is_empty())
        {
            return Ok(Some(assemble_soft_lod(
                &head.sections,
                head.indices,
                head.num_verts,
                r.position(),
            )?));
        }

        let skip_tail = |r: &mut BinaryReader<'a>| -> Result<()> {
            if !ed_stripped {
                if rel5_ver < 22 {
                    read_bulk(r, files)?; // RawPointIndices (FIntBulkData)
                } else {
                    skip_fixed_array(r, 4)?; // RawPointIndices (TArray<i32>)
                }
                if fn_ver >= 14 && ed_ver < 38 {
                    return Err(ParseError::Unsupported(
                        "uncooked UE4.22-4.24 SkeletalMesh without SoftVertices has unsupported FRawSkeletalMeshBulkData".into(),
                    ));
                } else if ed_ver >= 38 {
                    read_fstring_fixed(r)?; // RawSkeletalMeshBulkDataID
                    r.skip(8)?; // bIsBuildDataAvailable, bIsRawSkeletalMeshBulkDataEmpty
                }
            }
            skip_fixed_array(r, 4)?; // MeshToImportVertexMap
            r.skip(4)?; // MaxImportVertex
            if !av_stripped {
                r.skip(4)?; // NumTexCoords
            }
            if sv >= 17 {
                let prof_n = r.read_i32()?;
                let prof_n = count(r, prof_n, 16)?;
                if prof_n > 0 {
                    let sw_stride = skin_weight_profile_stride(ctx);
                    for _ in 0..prof_n {
                        r.skip(8)?; // FName
                        skip_fixed_array(r, sw_stride)?; // TArray<FRawSkinWeight>
                        skip_fixed_array(r, 10)?; // TArray<FVertInfluence>
                    }
                }
            }
            Ok(())
        };
        skip_tail(r).map_err(|e| wrap_stripped_lod_tail_err(e, &stage_head, r.position()))?;
    }

    let skip_model_tail = |r: &mut BinaryReader<'a>| -> Result<()> {
        r.skip(16)?; // SkeletalMeshModelGUID
        r.skip(4)?; // bGuidIsHash
        if !model_editor_stripped {
            if fn_ver >= 22 && main_ver < 57 {
                let bn = r.read_i32()?;
                for _ in 0..count(r, bn, 16)? {
                    read_bulk(r, files)?; // OriginalReductionSourceMeshData_DEPRECATED
                }
            } else if main_ver >= 57 {
                skip_fixed_array(r, 8)?; // InlineReductionCacheDatas
            }
        }
        Ok(())
    };
    skip_model_tail(r)
        .map_err(|e| wrap_stripped_lod_tail_err(e, "reduction data", r.position()))?;
    Ok(None)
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
    let mut section_chunks: Vec<i16> = Vec::new();
    let editor_sections = read_editor_sections(r, ctx, sv, &mut section_chunks)?;
    let mut sections: Vec<Section> = editor_sections
        .iter()
        .map(|es| Section {
            material: es.section.material,
            first_index: es.section.first_index,
            tris: es.section.tris,
            base_vertex: es.section.base_vertex,
            vertices: es.section.vertices,
            bone_map: es.section.bone_map.clone(),
            disabled: es.section.disabled,
        })
        .collect();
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

    let has_soft = editor_sections.iter().any(|s| !s.soft_vertices.is_empty());
    if r.remaining() < 2 {
        if has_soft {
            return assemble_soft_lod(
                &editor_sections,
                indices,
                (num_vertices > 0).then_some(num_vertices),
                r.position(),
            );
        }
        return Err(ParseError::Unsupported(
            "LOD0 of this SkeletalMesh has no vertex buffer".into(),
        ));
    }

    // FSkeletalMeshVertexBuffer
    let vstrip = r.read_bytes(2)?;
    if vstrip[0] & 2 != 0 || num_vertices == 0 {
        if has_soft {
            return assemble_soft_lod(
                &editor_sections,
                indices,
                (num_vertices > 0).then_some(num_vertices),
                r.position(),
            );
        }
        return Err(ParseError::Unsupported(
            "LOD0 of this SkeletalMesh is stripped".into(),
        ));
    }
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
    let first_index = r.read_u32()?;
    let tris = r.read_u32()?;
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
    let disabled = r.read_bool32()?; // bDisabled (4.19+)
    Ok(Section {
        material,
        first_index,
        tris,
        base_vertex,
        vertices,
        bone_map,
        disabled,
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

fn build(mesh: &mut IrSkeletalMesh, lod: Lod, materials: Vec<i32>, uncooked: bool) -> Result<()> {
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
        for (vi, vert) in mesh
            .vertices
            .iter_mut()
            .enumerate()
            .take(end)
            .skip(s.base_vertex as usize)
        {
            let Some(w) = lod.weights.get(vi) else {
                continue;
            };
            vert.influences = w
                .iter()
                .filter_map(|&(local, wt)| {
                    let bone = *s.bone_map.get(local as usize)? as usize;
                    (bone < bones).then_some(IrInfluence {
                        bone: bone as u32,
                        weight: wt,
                    })
                })
                .collect();
            // Invalid section-local indices and missing skeleton bones have no
            // influence. Normalize only the weights that survived both lookups.
            let total: f32 = vert.influences.iter().map(|i| i.weight).sum();
            if total > 0.0 {
                for inf in &mut vert.influences {
                    inf.weight /= total;
                }
            }
        }
    }
    // FBX writes the entire index buffer, including any gaps between sections.
    let mut enabled = lod.sections.iter().any(|s| s.disabled).then(Vec::new);
    let mut slots = materials.len();
    for s in &lod.sections {
        slots = slots.max(s.material.max(0) as usize + 1);
        if s.disabled {
            continue;
        }
        if uncooked && s.tris == 0 {
            continue;
        }
        let index_count = s
            .tris
            .checked_mul(3)
            .ok_or_else(|| ParseError::InvalidData {
                offset: 0,
                message: format!("skeletal mesh triangle count {} overflows", s.tris),
            })?;
        let range = section_range(s.first_index, index_count, lod.indices.len())?;
        let first = if let Some(indices) = &mut enabled {
            if range.len() > lod.indices.len() - indices.len() {
                return Err(ParseError::InvalidData {
                    offset: 0,
                    message: "enabled sections exceed the index buffer".into(),
                });
            }
            let start = indices.len() as u32;
            indices.extend_from_slice(&lod.indices[range]);
            start
        } else {
            range.start as u32
        };
        mesh.sections.push(IrMeshSection {
            material_index: s.material,
            first_index: first,
            index_count,
        });
    }
    if enabled.as_ref().is_some_and(Vec::is_empty) {
        return Err(ParseError::Unsupported(
            "LOD0 has no enabled triangles".into(),
        ));
    }
    mesh.indices = enabled.unwrap_or(lod.indices);
    // After dropping disabled sections: nothing writes their indices.
    validate_vertex_indices(&mesh.indices, n)?;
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

    fn two_sections() -> Lod {
        Lod {
            sections: (0..2)
                .map(|i| Section {
                    material: i as i32,
                    first_index: i * 3,
                    tris: 1,
                    base_vertex: i * 3,
                    vertices: 3,
                    bone_map: vec![],
                    disabled: false,
                })
                .collect(),
            indices: (0..6).collect(),
            positions: vec![[0.; 3]; 6],
            normals: vec![],
            uvs: vec![],
            weights: vec![],
        }
    }

    #[test]
    fn unmapped_weights_do_not_dilute_surviving_bones() {
        let mut lod = two_sections();
        lod.sections[0].bone_map = vec![1, 0, 99];
        lod.weights = vec![vec![(0, 3.), (1, 1.), (2, 4.), (3, 2.)], vec![(2, 1.)]];
        let mut mesh = IrSkeletalMesh::new("test");
        mesh.skeleton.add_bone(crate::ir::IrBone::new("root", -1));
        mesh.skeleton.add_bone(crate::ir::IrBone::new("tip", 0));
        build(&mut mesh, lod, vec![0, 0], false).unwrap();
        let inf = &mesh.vertices[0].influences;
        assert_eq!(inf.len(), 2);
        assert_eq!((inf[0].bone, inf[0].weight), (1, 0.75));
        assert_eq!((inf[1].bone, inf[1].weight), (0, 0.25));
        assert!(mesh.vertices[1].influences.is_empty());
    }

    #[test]
    fn fbx_omits_disabled_sections() {
        for disabled in 0..2 {
            let mut lod = two_sections();
            lod.sections[disabled].disabled = true;
            let mut mesh = IrSkeletalMesh::new("test");
            build(&mut mesh, lod, vec![0, 0], false).unwrap();
            assert_eq!(mesh.sections[0].first_index, 0);
            assert_eq!(
                mesh.indices,
                if disabled == 0 { [3, 4, 5] } else { [0, 1, 2] }
            );
            let fbx = crate::export::fbx::export_mesh(&mesh).unwrap();
            assert!(fbx.contains("PolygonVertexIndex: *3 {"));
        }
        // Neither a disabled nor an empty section can fail the mesh.
        let mut lod = two_sections();
        lod.sections[1].disabled = true;
        lod.indices[5] = 99;
        lod.sections[0].tris = 1;
        lod.sections.push(Section {
            material: 0,
            first_index: u32::MAX,
            tris: 0,
            base_vertex: 0,
            vertices: 0,
            bone_map: vec![],
            disabled: false,
        });
        let mut mesh = IrSkeletalMesh::new("test");
        build(&mut mesh, lod, vec![0, 0], false).unwrap();
        assert_eq!(mesh.indices, [0, 1, 2]);
        let mut lod = two_sections();
        for s in &mut lod.sections {
            s.disabled = true;
        }
        assert!(build(&mut IrSkeletalMesh::new("test"), lod, vec![], false).is_err());
    }

    #[test]
    fn cooked_skeletal_rejects_bad_indices_and_short_sections() {
        for bad_vertex in [true, false] {
            let mut lod = two_sections();
            if bad_vertex {
                lod.indices[5] = 6;
            } else {
                lod.indices.pop();
            }
            assert!(matches!(
                build(&mut IrSkeletalMesh::new("test"), lod, vec![], false),
                Err(ParseError::InvalidData { .. })
            ));
        }
    }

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
