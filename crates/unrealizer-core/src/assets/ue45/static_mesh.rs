// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE4/UE5 `StaticMesh`: cooked LODs, UE5 Nanite fallback (`nanite`), and
//! uncooked editor `SourceModels` (`FRawMesh` and `FMeshDescription` via
//! `FByteBulkData` or `FEditorBulkData`/`FPackageTrailer`) as an
//! [`IrSkeletalMesh`] with no bones (CUE4Parse `UStaticMesh.cs`,
//! `FStaticMeshRenderData.cs`, `FStaticMeshLODResources.cs`, UE5
//! `StaticMesh.cpp`, `StaticMeshSourceData.cpp`, `MeshDescription.cpp`).

use std::collections::{BTreeMap, HashMap};

use super::bulk::{read_bulk, read_bulk_inflated, read_editor_bulk, BulkFiles};
use super::nanite;
use super::props::{skip_class_serialization_control, skip_object_guid, Ctx, Prop, Props};
use crate::assets::common::export_class_name;
use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};
use crate::ir::{IrMeshMaterial, IrMeshSection, IrSkeletalMesh, IrVertex};
use crate::package::primitives::read_fstring_fixed;
use crate::package::{ExportEntry, ObjectRef, Package};

const MAX_MATERIAL_SLOTS: usize = 4096;
const MAX_FNAME_CLONED_BYTES: usize = 64 * 1024 * 1024;
const MAX_SOURCE_MODELS: usize = 64;
const MAX_MD_ELEMENTS: usize = 16_777_216;

/// One LOD's render buffers.
pub(crate) struct Buffers {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
}

/// `FEditorObjectVersion` (`E4B068ED-F49442E9-A231DA0B-2E46BB41`).
fn editor_ver(ctx: &Ctx) -> i32 {
    if let Some(cv) = ctx.custom_version(0xE4B068ED, 0xF49442E9, 0xA231DA0B, 0x2E46BB41) {
        return cv;
    }
    if ctx.ue5 > 0 || ctx.at_least(4, 26) {
        40
    } else if ctx.at_least(4, 25) {
        37
    } else if ctx.at_least(4, 24) {
        34
    } else if ctx.at_least(4, 22) {
        28
    } else if ctx.at_least(4, 20) {
        26
    } else if ctx.at_least(4, 14) {
        8
    } else {
        0
    }
}

/// `FRenderingObjectVersion` (`12F88B9F-88754AFC-A67CD90C-383ABD29`).
fn rendering_ver(ctx: &Ctx) -> i32 {
    if let Some(cv) = ctx.custom_version(0x12F88B9F, 0x88754AFC, 0xA67CD90C, 0x383ABD29) {
        return cv;
    }
    if ctx.ue5 >= 1011 {
        49
    } else if ctx.ue5 >= 1004 {
        45
    } else if ctx.at_least(4, 20) {
        26
    } else if ctx.at_least(4, 14) {
        10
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
    } else if ctx.at_least(4, 21) {
        17
    } else if ctx.at_least(4, 19) {
        12
    } else {
        0
    }
}

/// `FEnterpriseObjectVersion` (`9DFFBCD6-494F0158-E2211282-3C92A888`).
fn enterprise_ver(ctx: &Ctx) -> i32 {
    if let Some(cv) = ctx.custom_version(0x9DFFBCD6, 0x494F0158, 0xE2211282, 0x3C92A888) {
        return cv;
    }
    if ctx.ue5 > 0 || ctx.at_least(4, 25) {
        8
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

/// `FFortniteMainBranchObjectVersion` (`601D1886-AC644F84-AA16D3DE-0DEAC7D6`).
fn fortnite_ver(ctx: &Ctx) -> i32 {
    if let Some(cv) = ctx.custom_version(0x601D1886, 0xAC644F84, 0xAA16D3DE, 0x0DEAC7D6) {
        return cv;
    }
    if ctx.at_least(5, 6) {
        257
    } else if ctx.at_least(5, 4) {
        196
    } else if ctx.at_least(4, 24) {
        22
    } else if ctx.at_least(4, 22) {
        14
    } else {
        0
    }
}

pub fn read_static_mesh(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    ubulk: Option<&[u8]>,
) -> Result<IrSkeletalMesh> {
    let ctx = Ctx::new(pkg)?;
    let mut r = BinaryReader::new(data);
    r.seek(export.serial_offset as u64);
    skip_class_serialization_control(&mut r, &ctx)?;
    let props = ctx.read_object_props(&mut r, "StaticMesh")?;
    skip_object_guid(&mut r)?;

    let strip_bytes = r.read_bytes(2)?;
    let strip = [strip_bytes[0], strip_bytes[1]];
    let editor_stripped = strip[0] & 1 != 0;
    let cooked = if ctx.ue5 > 0 || ctx.ue4 >= 204 {
        r.read_bool32()?
    } else {
        false
    };
    r.skip(4)?; // BodySetup
    if ctx.ue5 > 0 || ctx.ue4 >= 216 {
        r.skip(4)?; // NavCollision
    }
    if !editor_stripped {
        if ctx.ue5 == 0 && ctx.ue4 < 242 {
            r.skip(16)?; // DummyThumbnailAngle (12B) + DummyThumbnailDistance (4B)
        }
        if rendering_ver(&ctx) < 49 {
            let _ = read_fstring_fixed(&mut r)?; // HighResSourceMeshName
            r.skip(4)?; // HighResSourceMeshCRC
        }
    }
    r.skip(16)?; // LightingGuid
    let sockets = r.read_i32()?;
    r.skip(count(&r, sockets, 4)? * 4)?;

    let files = BulkFiles {
        data,
        ubulk,
        uptnl: None,
        start: pkg.header.bulk_data_start_offset,
        ue4: ctx.ue4,
    };

    let mut editor_source: Option<SourceModelResult> = None;
    let mut native_section_info: HashMap<u32, i32> = HashMap::new();
    if !editor_stripped {
        let source_models = props.get("SourceModels").map(Prop::as_array).unwrap_or(&[]);
        let source_model_count = if !source_models.is_empty() {
            source_models.len()
        } else if matches!(props.get("SourceModels"), Some(Prop::Opaque)) {
            recover_opaque_source_models_count(export, data, &ctx)?
        } else {
            0
        };
        editor_source = read_source_models(
            &mut r,
            pkg,
            export,
            &ctx,
            &files,
            source_models,
            source_model_count,
        )?;
        if editor_ver(&ctx) < 10 && release_ver(&ctx) < 5 {
            let map_len = read_count(&mut r, 16)?;
            for _ in 0..map_len {
                let key = r.read_u32()?;
                let mat_idx = r.read_i32()?;
                if mat_idx < 0 || mat_idx as usize >= MAX_MATERIAL_SLOTS {
                    return Err(ParseError::InvalidData {
                        offset: r.position(),
                        message: format!(
                            "StaticMesh SectionInfoMap MaterialIndex {mat_idx} out of range"
                        ),
                    });
                }
                r.skip(8)?; // bEnableCollision, bCastShadow
                native_section_info.insert(key, mat_idx);
            }
        }
    }

    let mut found = None;
    let mut tail_mats: Vec<i32> = Vec::new();
    let mut tail_mat_infos: Vec<StaticMaterialInfo> = Vec::new();

    if !cooked {
        if let Some(src) = editor_source {
            if let Ok(infos) = read_uncooked_tail_materials(&mut r, &ctx, editor_stripped) {
                tail_mats = infos.iter().map(|m| m.mat_ref).collect();
                tail_mat_infos = infos;
            }
            let (sections, buffers) =
                finalize_source_model(src, &props, &native_section_info, &tail_mat_infos);
            found = Some((sections, buffers));
        } else {
            // Optional cached editor RenderData fallback if a caller/fixture supplies it.
            let saved_pos = r.position();
            found = try_read_cached_editor_render_data(&mut r, &ctx, &files);
            if found.is_none() {
                r.seek(saved_pos);
                return Err(ParseError::Unsupported(
                    "this uncooked StaticMesh has no SourceModels geometry and no cached RenderData"
                        .into(),
                ));
            }
        }
    } else {
        let lods = r.read_i32()?;
        let lods = count(&r, lods, 8)?;
        let need_tail_mats =
            ctx.at_least(4, 14) && !ctx.at_least(4, 23) && !props_have_materials(&props);
        let mut tail_ok = need_tail_mats;
        for _ in 0..lods {
            let (sections, buffers, lod_strip) = match read_lod_with_strip(&mut r, &ctx, &files) {
                Ok(v) => v,
                Err(e) => {
                    if found.is_some() {
                        tail_ok = false;
                        break;
                    }
                    return Err(e);
                }
            };
            let Some(b) = buffers else {
                continue; // Stripped LODs have no buffer tail.
            };
            let sec_len = sections.len();
            let empty = b.positions.is_empty();
            if found.is_none() && !empty && !b.indices.is_empty() {
                found = Some((sections, b));
                if !need_tail_mats {
                    break;
                }
            }
            if tail_ok && (empty || skip_legacy_lod_tail(&mut r, &ctx, lod_strip, sec_len).is_err())
            {
                tail_ok = false;
                if found.is_some() {
                    break;
                }
            }
        }
        if tail_ok && found.is_some() {
            tail_mats = read_post_lod_materials(&mut r, &ctx, lods, cooked).unwrap_or_default();
        }
        if found.is_none() && ctx.at_least(5, 0) {
            r.skip(1)?; // NumInlinedLODs (UE4.23+)
            found = nanite::read_nanite_resources(&mut r, &ctx, &files)?;
        }
        if found.is_none() {
            if let Some(src) = editor_source {
                let (sections, buffers) =
                    finalize_source_model(src, &props, &native_section_info, &tail_mat_infos);
                found = Some((sections, buffers));
            }
        }
    }

    let (sections, b) = found.ok_or_else(|| {
        ParseError::Unsupported(
            "no LOD of this StaticMesh has geometry here (streamed LODs need the package's .ubulk)"
                .into(),
        )
    })?;

    validate_vertex_indices(&b.indices, b.positions.len())?;
    let name = export.object_name.clone();
    let mut mesh = IrSkeletalMesh::new(name);
    mesh.meters_per_uu = crate::ir::METERS_PER_UU_UE45;
    for (i, p) in b.positions.iter().enumerate() {
        let mut v = IrVertex::new(*p, b.uvs.get(i).copied().unwrap_or_default());
        v.normal = b.normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
        mesh.add_vertex(v);
    }
    mesh.indices = b.indices;
    for mut s in sections {
        if s.material_index < 0 || s.material_index as usize >= MAX_MATERIAL_SLOTS {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!(
                    "StaticMesh section material_index {} out of range (max {})",
                    s.material_index,
                    MAX_MATERIAL_SLOTS - 1
                ),
            });
        }
        s.first_index =
            section_range(s.first_index, s.index_count, mesh.indices.len())?.start as u32;
        mesh.sections.push(s);
    }
    mesh.ensure_smooth_normals();
    mesh.materials = material_slots(&props, &mesh.sections);
    if !tail_mats.is_empty() && mesh.materials.iter().all(|m| m.texture_ref == 0) {
        if mesh.materials.len() < tail_mats.len() {
            for i in mesh.materials.len()..tail_mats.len() {
                mesh.materials.push(IrMeshMaterial {
                    skin_index: i as i32,
                    ..Default::default()
                });
            }
        }
        for (slot, &mref) in mesh.materials.iter_mut().zip(&tail_mats) {
            // A bad reference leaves a hole. Sections still use the original slot indices.
            slot.texture_ref = material_ref(mref, pkg.imports.len(), pkg.exports.len());
        }
    }
    Ok(mesh)
}

pub(super) fn validate_vertex_indices(indices: &[u32], vertices: usize) -> Result<()> {
    if let Some(index) = indices.iter().find(|&&v| v as usize >= vertices) {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("index {index} out of bounds for {vertices} vertices"),
        });
    }
    Ok(())
}

pub(super) fn section_range(first: u32, count: u32, len: usize) -> Result<std::ops::Range<usize>> {
    // An empty section draws nothing, wherever it says it starts.
    let first = if count == 0 {
        first.min(len as u32)
    } else {
        first
    };
    first
        .checked_add(count)
        .filter(|&end| end as usize <= len)
        .map(|end| first as usize..end as usize)
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: format!("section range {first} + {count} exceeds {len} indices"),
        })
}

fn material_ref(raw: i32, imports: usize, exports: usize) -> i32 {
    match ObjectRef::from_raw(raw) {
        ObjectRef::Import(i) if (i as usize) < imports => raw,
        ObjectRef::Export(i) if (i as usize) < exports => raw,
        _ => 0,
    }
}

fn props_have_materials(props: &Props) -> bool {
    props
        .get("StaticMaterials")
        .or_else(|| props.get("Materials"))
        .map(|p| {
            p.as_array().iter().any(|m| match m {
                Prop::Struct(_, s) => {
                    s.get("MaterialInterface")
                        .and_then(Prop::as_object)
                        .unwrap_or(0)
                        != 0
                }
                other => other.as_object().unwrap_or(0) != 0,
            })
        })
        .unwrap_or(false)
}

fn skip_weighted_sampler(r: &mut BinaryReader) -> Result<()> {
    let prob = r.read_i32()?;
    r.skip(count(r, prob, 4)? * 4)?;
    let alias = r.read_i32()?;
    r.skip(count(r, alias, 4)? * 4)?;
    r.skip(4) // TotalWeight
}

fn skip_legacy_lod_tail(
    r: &mut BinaryReader,
    ctx: &Ctx,
    strip: [u8; 2],
    section_count: usize,
) -> Result<()> {
    // VER_UE4_SOUND_CONCURRENCY_PACKAGE (489) / CDSF_ReversedIndexBuffer (0x04)
    if ctx.ue4 >= 489 && strip[1] & 4 == 0 {
        read_indices(r, ctx)?; // ReversedIndexBuffer
        read_indices(r, ctx)?; // DepthOnlyIndexBuffer
        read_indices(r, ctx)?; // ReversedDepthOnlyIndexBuffer
    } else {
        read_indices(r, ctx)?; // DepthOnlyIndexBuffer
    }
    if strip[0] & 1 == 0 {
        read_indices(r, ctx)?; // WireframeIndexBuffer
    }
    if strip[1] & 8 == 0 {
        read_indices(r, ctx)?; // AdjacencyIndexBuffer
    }
    if ctx.at_least(4, 16) && !ctx.ver.is_ut4() {
        for _ in 0..section_count {
            skip_weighted_sampler(r)?;
        }
        skip_weighted_sampler(r)?;
    }
    Ok(())
}

fn read_post_lod_materials(
    r: &mut BinaryReader,
    ctx: &Ctx,
    lods: usize,
    cooked: bool,
) -> Result<Vec<i32>> {
    // UE4.5+ optional per-LOD DistanceFieldVolumeData before Bounds.
    if cooked && ctx.ue4 >= 382 {
        let mut df_stripped = false;
        if ctx.ue4 >= 413 {
            let strip2 = r.read_bytes(2)?;
            df_stripped = strip2[0] & 2 != 0;
            if ctx.at_least(4, 21) {
                df_stripped |= strip2[1] & 1 != 0;
            }
        }
        if !df_stripped {
            for _ in 0..lods {
                if r.read_bool32()? {
                    let elem = if ctx.at_least(4, 16) { 1 } else { 2 };
                    let cnt = r.read_i32()?;
                    r.skip(count(r, cnt, elem)? * elem)?;
                    r.skip(12)?; // Size (FIntVector)
                    r.skip(if ctx.lwc() { 49 } else { 25 })?; // LocalBoundingBox (FBox)
                    if ctx.at_least(4, 16) {
                        r.skip(8)?; // DistanceMinMax
                    }
                    r.skip(12)?; // bMeshWasClosed, bBuiltAsIfTwoSided, bMeshWasPlane
                }
            }
        }
    }
    // Bounds (Origin 3 + BoxExtent 3 + SphereRadius 1): 28 bytes (56 with LWC).
    r.skip(if ctx.lwc() { 56 } else { 28 })?;
    // bLODsShareStaticLighting: present in UE4 except vanilla UE4.15.
    if ctx.ver.is_ut4() || !(ctx.at_least(4, 15) && !ctx.at_least(4, 16)) {
        r.skip(4)?;
    }
    // ScreenSize[MAX_STATIC_LODS_UE4 = 8]
    for _ in 0..8 {
        if ctx.at_least(4, 20) {
            r.skip(4)?; // bFloatCooked
        }
        r.skip(4)?;
    }
    if cooked && ctx.at_least(4, 20) {
        let has_occluder = r.read_bool32()?;
        if has_occluder {
            bulk_array(r)?;
            bulk_array(r)?;
        }
    }
    let has_speedtree = r.read_bool32()?;
    if has_speedtree {
        return Ok(Vec::new());
    }
    let n = r.read_i32()?;
    let n = count(r, n, 12)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let mat_ref = r.read_i32()?;
        r.skip(8)?; // MaterialSlotName
        if !cooked {
            r.skip(8)?; // ImportedMaterialSlotName
        }
        if ctx.at_least(4, 14) {
            r.skip(24)?; // FMeshUVChannelInfo
        }
        out.push(mat_ref);
    }
    Ok(out)
}

/// One `IrMeshMaterial` per material slot, pointing at the slot's material
/// object (`StaticMaterials[i].MaterialInterface`).
pub(crate) fn material_slots(props: &Props, sections: &[IrMeshSection]) -> Vec<IrMeshMaterial> {
    let listed: Vec<i32> = props
        .get("StaticMaterials")
        .or_else(|| props.get("Materials"))
        .map(|p| {
            p.as_array()
                .iter()
                .map(|m| match m {
                    Prop::Struct(_, s) => s
                        .get("MaterialInterface")
                        .and_then(Prop::as_object)
                        .unwrap_or(0),
                    other => other.as_object().unwrap_or(0),
                })
                .collect()
        })
        .unwrap_or_default();
    let cap = MAX_MATERIAL_SLOTS.max(listed.len());
    let slots = sections
        .iter()
        .filter(|s| s.material_index >= 0)
        .map(|s| (s.material_index as usize).saturating_add(1).min(cap))
        .max()
        .unwrap_or(0)
        .max(listed.len());
    (0..slots)
        .map(|i| IrMeshMaterial {
            texture_ref: listed.get(i).copied().unwrap_or(0),
            skin_index: i as i32,
            ..Default::default()
        })
        .collect()
}

pub(crate) fn count(r: &BinaryReader, n: i32, min_elem: usize) -> Result<usize> {
    if n < 0 || (n as usize).saturating_mul(min_elem) > r.remaining() {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("bad element count {n}"),
        });
    }
    Ok(n as usize)
}

pub(crate) fn read_count(r: &mut BinaryReader, min_elem: usize) -> Result<usize> {
    let n = r.read_i32()?;
    count(r, n, min_elem)
}

fn read_lod_with_strip<'a>(
    r: &mut BinaryReader<'a>,
    ctx: &Ctx,
    files: &BulkFiles<'a>,
) -> Result<(Vec<IrMeshSection>, Option<Buffers>, [u8; 2])> {
    let strip_bytes = r.read_bytes(2)?;
    let strip = [strip_bytes[0], strip_bytes[1]];
    let av_stripped = strip[0] & 2 != 0;
    let min_lod_stripped = strip[1] & 2 != 0;
    let n = r.read_i32()?;
    let mut sections = Vec::new();
    for _ in 0..count(r, n, 28)? {
        let material_index = r.read_i32()?;
        if material_index < 0 || material_index as usize >= MAX_MATERIAL_SLOTS {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!("StaticMesh section MaterialIndex {material_index} out of range"),
            });
        }
        let first_index = r.read_u32()?;
        let tris = r.read_u32()?;
        r.skip(8)?; // Min/MaxVertexIndex
        r.skip(8)?; // bEnableCollision, bCastShadow
        if ctx.at_least(4, 25) {
            r.skip(4)?; // bForceOpaque
        }
        if ctx.at_least(4, 26) {
            r.skip(4)?; // bVisibleInRayTracing
        }
        if ctx.at_least(5, 1) {
            r.skip(4)?; // bAffectDistanceFieldLighting
        }
        let index_count = tris.checked_mul(3).ok_or_else(|| ParseError::InvalidData {
            offset: r.position(),
            message: format!("static mesh triangle count {tris} overflows"),
        })?;
        sections.push(IrMeshSection {
            material_index,
            first_index,
            index_count,
        });
    }
    if ctx.at_least(5, 6) {
        r.skip(7 * 4)?; // SourceMeshBounds (FBoxSphereBounds3f)
    }
    r.skip(4)?; // MaxDeviation

    if !ctx.at_least(4, 23) {
        if av_stripped || min_lod_stripped {
            return Ok((sections, None, strip));
        }
        return Ok((sections, Some(read_buffers(r, ctx)?), strip));
    }

    let cooked_out = r.read_bool32()?;
    let inlined = r.read_bool32()?;
    if av_stripped || cooked_out {
        // FStaticMeshBuffersSize is omitted when AV-stripped or cooked out (UE5 Nanite-only).
        return Ok((sections, None, strip));
    }
    if ctx.at_least(5, 5) {
        r.skip(4)?; // bHasRayTracingGeometry
    }
    if inlined {
        let (buf_strip, b) = read_buffers_inlined_with_strip(r, ctx)?;
        if !b.positions.is_empty() && !b.indices.is_empty() {
            // The rest of an inlined LOD is not needed once it has geometry.
            return Ok((sections, Some(b), strip));
        }
        // Empty inlined LOD: advance past trailing buffers so subsequent LODs / Nanite align.
        skip_inlined_lod_buffers_tail(r, ctx, buf_strip, sections.len())?;
        return Ok((sections, None, strip));
    }
    let payload = read_bulk(r, files)?;
    r.skip(8)?; // DepthOnlyNumTriangles + packed flags
    r.skip(4 * 4 + 2 * 4 + 2 * 4 + 5 * 2 * 4)?; // buffer metadata
    if !ctx.at_least(5, 0) {
        r.skip(2 * 4)?; // AdjacencyIndexBuffer
    }
    if ctx.at_least(5, 6) {
        r.skip(6 * 4)?; // RawDataHeader
    }
    r.skip(12)?; // FStaticMeshBuffersSize
    let buffers = match payload {
        Some(bytes) => {
            let mut br = BinaryReader::new(bytes);
            Some(read_buffers_inlined(&mut br, ctx)?)
        }
        None => None,
    };
    Ok((sections, buffers, strip))
}

/// `SerializeBuffers` (UE4.23+): strip flags, then the four buffers.
fn read_buffers_inlined(r: &mut BinaryReader, ctx: &Ctx) -> Result<Buffers> {
    let (_, b) = read_buffers_inlined_with_strip(r, ctx)?;
    Ok(b)
}

fn read_buffers_inlined_with_strip(r: &mut BinaryReader, ctx: &Ctx) -> Result<([u8; 2], Buffers)> {
    let sb = r.read_bytes(2)?;
    let strip = [sb[0], sb[1]];
    let b = read_buffers(r, ctx)?;
    Ok((strip, b))
}

fn skip_inlined_lod_buffers_tail(
    r: &mut BinaryReader,
    ctx: &Ctx,
    buf_strip: [u8; 2],
    section_count: usize,
) -> Result<()> {
    if buf_strip[1] & 4 == 0 {
        read_indices(r, ctx)?; // ReversedIndexBuffer
    }
    read_indices(r, ctx)?; // DepthOnlyIndexBuffer
    if buf_strip[1] & 4 == 0 {
        read_indices(r, ctx)?; // ReversedDepthOnlyIndexBuffer
    }
    if buf_strip[0] & 1 == 0 {
        read_indices(r, ctx)?; // WireframeIndexBuffer
    }
    if !ctx.at_least(5, 0) && buf_strip[1] & 8 == 0 {
        read_indices(r, ctx)?; // AdjacencyIndexBuffer
    }
    if ctx.at_least(5, 6) && buf_strip[1] & 8 == 0 {
        r.skip(24)?; // RawDataHeader
        bulk_array(r)?; // RayTracingGeometry RawData
    }
    for _ in 0..section_count {
        skip_weighted_sampler(r)?;
    }
    skip_weighted_sampler(r)?;
    r.skip(12)?; // FStaticMeshBuffersSize
    Ok(())
}

fn read_buffers(r: &mut BinaryReader, ctx: &Ctx) -> Result<Buffers> {
    let positions = read_positions(r)?;
    let (normals, uvs) = read_static_vertices(r, ctx)?;
    skip_colors(r)?;
    let indices = read_indices(r, ctx)?;
    Ok(Buffers {
        positions,
        normals,
        uvs,
        indices,
    })
}

/// `TResourceArray::BulkSerialize`: element size, count, then the bytes.
pub(crate) fn bulk_array<'a>(r: &mut BinaryReader<'a>) -> Result<(usize, usize, &'a [u8])> {
    let at = r.position();
    let size = r.read_i32()?;
    let n = r.read_i32()?;
    if size < 0 || n < 0 {
        return Err(ParseError::InvalidData {
            offset: at,
            message: format!("bulk array of {n} x {size} bytes"),
        });
    }
    let (size, n) = (size as usize, n as usize);
    let bytes = r.read_bytes(size.checked_mul(n).ok_or(ParseError::InvalidData {
        offset: at,
        message: "bulk array too large".into(),
    })?)?;
    Ok((size, n, bytes))
}

pub(crate) fn f32_at(b: &[u8], o: usize) -> f32 {
    f32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

pub(crate) fn half(h: u16) -> f32 {
    crate::assets::ue3::mesh::half_to_f32(h)
}

pub(crate) fn read_positions(r: &mut BinaryReader) -> Result<Vec<[f32; 3]>> {
    r.skip(4)?; // Stride
    let n = r.read_i32()?;
    let (size, count, bytes) = bulk_array(r)?;
    if (n > 0 && count != n as usize)
        || (count > 0 && size != 12)
        || bytes.len() < count.saturating_mul(12)
    {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("position buffer: {count} x {size} bytes for {n} vertices"),
        });
    }
    Ok((0..count)
        .map(|i| {
            [
                f32_at(bytes, i * 12),
                f32_at(bytes, i * 12 + 4),
                f32_at(bytes, i * 12 + 8),
            ]
        })
        .collect())
}

/// Decodes the tangent basis normal (`TangentZ`).
pub(crate) fn packed_normal(b: &[u8], high_precision: bool, xor: bool) -> [f32; 3] {
    if high_precision {
        let c = |i: usize| {
            let mut v = u16::from_le_bytes([b[i * 2], b[i * 2 + 1]]) as u32;
            if xor {
                v ^= 0x8000;
            }
            (v as f32 - 32767.5) / 32767.5
        };
        [c(0), c(1), c(2)]
    } else {
        let c = |i: usize| (b[i] ^ if xor { 0x80 } else { 0 }) as f32 / 127.5 - 1.0;
        [c(0), c(1), c(2)]
    }
}

type NormalsAndUvs = (Vec<[f32; 3]>, Vec<[f32; 2]>);

pub(crate) fn read_static_vertices(r: &mut BinaryReader, ctx: &Ctx) -> Result<NormalsAndUvs> {
    let strip = r.read_bytes(2)?;
    let uv_sets = r.read_i32()?.max(0) as usize;
    if !ctx.at_least(4, 19) {
        r.skip(4)?; // Strides
    }
    let n = r.read_i32()?.max(0) as usize;
    let full_uvs = r.read_bool32()?;
    let high = if ctx.at_least(4, 12) {
        r.read_bool32()?
    } else {
        false
    };
    if strip[0] & 2 != 0 {
        return Ok((Vec::new(), Vec::new()));
    }
    let xor = ctx.at_least(4, 20);
    let tangent_size = if high { 16 } else { 8 };
    let uv_size = if full_uvs { 8 } else { 4 };
    let uv = |b: &[u8]| -> [f32; 2] {
        if full_uvs {
            [f32_at(b, 0), f32_at(b, 4)]
        } else {
            [
                half(u16::from_le_bytes([b[0], b[1]])),
                half(u16::from_le_bytes([b[2], b[3]])),
            ]
        }
    };
    let bad = |what: &str, size: usize, count: usize| ParseError::InvalidData {
        offset: 0,
        message: format!("static mesh {what}: {count} x {size} bytes for {n} vertices"),
    };
    let mut normals = Vec::with_capacity(n.min(65_536));
    let mut uvs = Vec::with_capacity(n.min(65_536));
    if !ctx.at_least(4, 19) {
        let (size, count, bytes) = bulk_array(r)?;
        if count != n || size != tangent_size + uv_size * uv_sets || uv_sets == 0 {
            return Err(bad("vertex items", size, count));
        }
        for i in 0..n {
            let item = &bytes[i * size..];
            normals.push(packed_normal(&item[tangent_size / 2..], high, xor));
            uvs.push(uv(&item[tangent_size..]));
        }
        return Ok((normals, uvs));
    }
    let (size, count, bytes) = bulk_array(r)?;
    if count != n || size != tangent_size {
        return Err(bad("tangents", size, count));
    }
    for i in 0..n {
        normals.push(packed_normal(&bytes[i * size + size / 2..], high, xor));
    }
    let (size, count, bytes) = bulk_array(r)?;
    let need_uvs = n
        .checked_mul(uv_sets)
        .ok_or_else(|| bad("texture coordinates", size, count))?;
    if uv_sets == 0 || size != uv_size || count < need_uvs {
        return Err(bad("texture coordinates", size, count));
    }
    for i in 0..n {
        uvs.push(uv(&bytes[i * uv_sets * size..]));
    }
    Ok((normals, uvs))
}

pub(crate) fn skip_colors(r: &mut BinaryReader) -> Result<()> {
    let strip = r.read_bytes(2)?;
    r.skip(4)?; // Stride
    let n = r.read_i32()?;
    if strip[0] & 2 == 0 && n > 0 {
        bulk_array(r)?;
    }
    Ok(())
}

pub(crate) fn read_indices(r: &mut BinaryReader, ctx: &Ctx) -> Result<Vec<u32>> {
    let wide = r.read_bool32()?;
    let (_, _, bytes) = bulk_array(r)?;
    if ctx.at_least(4, 25) {
        r.skip(4)?; // bShouldExpandTo32Bit
    }
    Ok(if wide {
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

enum SourceModelResult {
    RawMesh {
        buffers: Buffers,
        sections: Vec<IrMeshSection>,
    },
    MeshDesc {
        positions: Vec<[f32; 3]>,
        normals: Vec<[f32; 3]>,
        uvs: Vec<[f32; 2]>,
        /// Triangles grouped by `(polygon_group_id, polygon_group_imported_slot_name)`.
        groups: Vec<(i32, Option<String>, Vec<[u32; 3]>)>,
    },
}

#[derive(Debug, Clone)]
struct StaticMaterialInfo {
    mat_ref: i32,
    slot_name: Option<String>,
    imported_slot_name: Option<String>,
}

fn recover_opaque_source_models_count(
    export: &ExportEntry,
    data: &[u8],
    ctx: &Ctx,
) -> Result<usize> {
    if ctx.unversioned_props || ctx.ue5 >= 1012 {
        return Ok(0);
    }
    let mut r = BinaryReader::new(data);
    r.seek(export.serial_offset as u64);
    skip_class_serialization_control(&mut r, ctx)?;
    loop {
        let name = ctx.name(&mut r)?;
        if name == "None" {
            break;
        }
        let ty = ctx.name(&mut r)?;
        let size = r.read_i32()?;
        let _array_idx = r.read_i32()?;
        match ty.as_str() {
            "StructProperty" => {
                let _ = ctx.name(&mut r)?;
                if ctx.ue4 >= 441 {
                    r.skip(16)?;
                }
            }
            "BoolProperty" => {
                r.skip(1)?;
            }
            "ByteProperty" | "EnumProperty" => {
                let _ = ctx.name(&mut r)?;
            }
            "ArrayProperty" => {
                if ctx.ue4 >= 282 {
                    let _ = ctx.name(&mut r)?;
                }
            }
            "SetProperty" | "OptionalProperty" => {
                if ty == "OptionalProperty" || ctx.ue4 >= 509 {
                    let _ = ctx.name(&mut r)?;
                }
            }
            "MapProperty" if ctx.ue4 >= 509 => {
                let _ = ctx.name(&mut r)?;
                let _ = ctx.name(&mut r)?;
            }
            _ => {}
        }
        if ctx.ue4 >= 503 && r.read_u8()? != 0 {
            r.skip(16)?;
        }
        if ctx.ue5 >= 1011 {
            let ext = r.read_u8()?;
            if ext & 0x02 != 0 {
                r.skip(2)?;
            }
        }
        if size < 0 {
            return Ok(0);
        }
        let start = r.position();
        if name == "SourceModels" && ty == "ArrayProperty" && size >= 4 {
            let n = r.read_i32()?;
            if n < 0 || (n as usize) > MAX_SOURCE_MODELS {
                return Err(ParseError::InvalidData {
                    offset: r.position(),
                    message: format!(
                        "StaticMesh SourceModels count {n} out of range (max {MAX_SOURCE_MODELS})"
                    ),
                });
            }
            return Ok(n as usize);
        }
        r.seek(start + size as u64);
    }
    Ok(0)
}

fn read_source_models<'a>(
    r: &mut BinaryReader<'a>,
    pkg: &Package,
    export: &ExportEntry,
    ctx: &Ctx,
    files: &BulkFiles<'a>,
    source_models: &[Prop],
    source_model_count: usize,
) -> Result<Option<SourceModelResult>> {
    let ed_ver = editor_ver(ctx);
    let main_ver = ue5_main_ver(ctx);
    let ent_ver = enterprise_ver(ctx);

    let mut out: Option<SourceModelResult> = None;

    if ed_ver < 28 {
        // Era 1 (UE4.0–UE4.21): inline FRawMeshBulkData per SourceModel.
        for _ in 0..source_model_count {
            let payload = read_bulk_inflated(r, files)?;
            r.skip(16)?; // Guid
            r.skip(4)?; // bGuidIsHash
            if out.is_none() {
                if let Some(bytes) = payload {
                    if !bytes.is_empty() {
                        if let Some((sections, buffers)) = parse_raw_mesh(&bytes)? {
                            out = Some(SourceModelResult::RawMesh { buffers, sections });
                        }
                    }
                }
            }
        }
    } else if main_ver < 25 {
        // Era 2 (UE4.22–UE4.27): inline bIsValid + FMeshDescriptionBulkData.
        for _ in 0..source_model_count {
            let is_valid = r.read_bool32()?;
            if is_valid {
                let payload = if main_ver < 41 {
                    read_bulk_inflated(r, files)?
                } else {
                    read_editor_bulk(r, files.data)?
                };
                if ed_ver >= 29 {
                    r.skip(16)?; // Guid
                }
                if ent_ver >= 8 {
                    r.skip(4)?; // bGuidIsHash
                }
                if out.is_none() {
                    if let Some(bytes) = payload {
                        if !bytes.is_empty() {
                            if let Some(md) = parse_mesh_description(&bytes, ctx)? {
                                out = Some(md);
                            }
                        }
                    }
                }
            }
        }
    } else {
        // Era 3 (UE5.0+): StaticMeshDescriptionBulkData ObjectProperty -> child export.
        let mut candidate_refs: Vec<i32> = source_models
            .iter()
            .filter_map(|sm| {
                sm.as_struct()
                    .and_then(|s| s.get("StaticMeshDescriptionBulkData"))
                    .and_then(Prop::as_object)
            })
            .filter(|&r| r > 0)
            .collect();

        if candidate_refs.is_empty() {
            // Fallback when SourceModels failed property decoding (`Prop::Opaque`):
            // collect child `StaticMeshDescriptionBulkData` exports owned by this StaticMesh,
            // preferring LOD bulk exports over `HiResMeshDescription`.
            // Note: `ObjectRef::Export(oi)` is 0-based (see `package::object_ref::ObjectRef::from_raw`),
            // matching `sm_idx` in `pkg.exports`. Reject exports owned by any other export/import,
            // and allow `ObjectRef::Null` only when unambiguous (at most one `StaticMesh` export).
            let sm_idx = pkg.exports.iter().position(|e| {
                e.serial_offset == export.serial_offset && e.object_name == export.object_name
            });
            let static_mesh_count = pkg
                .exports
                .iter()
                .filter(|e| export_class_name(pkg, e) == "StaticMesh")
                .count();
            let mut normal = Vec::new();
            let mut hires = Vec::new();
            let mut null_normal = Vec::new();
            let mut null_hires = Vec::new();
            for (idx, e) in pkg.exports.iter().enumerate() {
                if export_class_name(pkg, e) != "StaticMeshDescriptionBulkData" {
                    continue;
                }
                let obj_ref = (idx + 1) as i32;
                match (sm_idx, e.outer) {
                    (Some(si), crate::package::ObjectRef::Export(oi)) if oi as usize == si => {
                        if e.object_name.contains("HiRes") {
                            hires.push(obj_ref);
                        } else {
                            normal.push(obj_ref);
                        }
                    }
                    (_, crate::package::ObjectRef::Export(_))
                    | (_, crate::package::ObjectRef::Import(_)) => {}
                    (_, crate::package::ObjectRef::Null) if static_mesh_count <= 1 => {
                        if e.object_name.contains("HiRes") {
                            null_hires.push(obj_ref);
                        } else {
                            null_normal.push(obj_ref);
                        }
                    }
                    (_, crate::package::ObjectRef::Null) => {}
                }
            }
            if !normal.is_empty() || !hires.is_empty() {
                candidate_refs.extend(normal);
                candidate_refs.extend(hires);
            } else {
                candidate_refs.extend(null_normal);
                candidate_refs.extend(null_hires);
            }
        }

        for obj_ref in candidate_refs {
            let Some(child_export) = pkg.exports.get((obj_ref - 1) as usize) else {
                continue;
            };
            let mut cr = BinaryReader::new(files.data);
            cr.seek(child_export.serial_offset as u64);
            skip_class_serialization_control(&mut cr, ctx)?;
            let child_class = export_class_name(pkg, child_export);
            let _child_props = ctx.read_object_props(&mut cr, &child_class)?;
            skip_object_guid(&mut cr)?;
            let payload = if main_ver < 41 {
                read_bulk_inflated(&mut cr, files)?
            } else {
                read_editor_bulk(&mut cr, files.data)?
            };
            if let Some(bytes) = payload {
                if !bytes.is_empty() {
                    if let Some(md) = parse_mesh_description(&bytes, ctx)? {
                        out = Some(md);
                        break;
                    }
                }
            }
        }
    }

    Ok(out)
}

fn read_uncooked_tail_materials(
    r: &mut BinaryReader,
    ctx: &Ctx,
    editor_stripped: bool,
) -> Result<Vec<StaticMaterialInfo>> {
    if ctx.ue5 > 0 || ctx.ue4 >= 235 {
        let has_speedtree = r.read_bool32()?;
        if has_speedtree {
            return Ok(Vec::new());
        }
    }
    if editor_ver(ctx) < 8 {
        return Ok(Vec::new());
    }
    let n = r.read_i32()?;
    let n = count(r, n, 12)?;
    let rend_ver = rendering_ver(ctx);
    let fn_ver = fortnite_ver(ctx);
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let mat_ref = r.read_i32()?;
        let slot_name = ctx.name(r)?;
        let imported_slot_name = if !editor_stripped {
            Some(ctx.name(r)?)
        } else {
            None
        };
        if rend_ver >= 10 {
            r.skip(24)?; // FMeshUVChannelInfo
        }
        if fn_ver >= 196 {
            r.skip(4)?; // OverlayMaterialInterface
        }
        out.push(StaticMaterialInfo {
            mat_ref,
            slot_name: Some(slot_name),
            imported_slot_name,
        });
    }
    Ok(out)
}

fn props_material_infos(props: &Props) -> Vec<StaticMaterialInfo> {
    props
        .get("StaticMaterials")
        .or_else(|| props.get("Materials"))
        .map(|p| {
            p.as_array()
                .iter()
                .map(|m| match m {
                    Prop::Struct(_, s) => StaticMaterialInfo {
                        mat_ref: s
                            .get("MaterialInterface")
                            .and_then(Prop::as_object)
                            .unwrap_or(0),
                        slot_name: s
                            .get("MaterialSlotName")
                            .and_then(Prop::as_str)
                            .map(str::to_string),
                        imported_slot_name: s
                            .get("ImportedMaterialSlotName")
                            .and_then(Prop::as_str)
                            .map(str::to_string),
                    },
                    other => StaticMaterialInfo {
                        mat_ref: other.as_object().unwrap_or(0),
                        slot_name: None,
                        imported_slot_name: None,
                    },
                })
                .collect()
        })
        .unwrap_or_default()
}

fn props_section_info_map(props: &Props) -> HashMap<u32, i32> {
    let mut map = HashMap::new();
    let Some(Prop::Struct(_, inner)) = props.get("SectionInfoMap") else {
        return map;
    };
    let Some(Prop::Map(entries)) = inner.get("Map") else {
        return map;
    };
    for (k, v) in entries {
        if let (Some(key), Some(mat_idx)) = (
            k.as_i64(),
            v.as_struct()
                .and_then(|s| s.get("MaterialIndex"))
                .and_then(Prop::as_i64),
        ) {
            if key >= 0 && mat_idx >= 0 && (mat_idx as usize) < MAX_MATERIAL_SLOTS {
                map.insert(key as u32, mat_idx as i32);
            }
        }
    }
    map
}

fn finalize_source_model(
    src: SourceModelResult,
    props: &Props,
    native_section_info: &HashMap<u32, i32>,
    tail_mat_infos: &[StaticMaterialInfo],
) -> (Vec<IrMeshSection>, Buffers) {
    let prop_sec_map = props_section_info_map(props);
    let resolve_lod0_mat = |raw_mat: i32| -> i32 {
        let key = raw_mat.max(0) as u32;
        native_section_info
            .get(&key)
            .or_else(|| prop_sec_map.get(&key))
            .copied()
            .unwrap_or_else(|| raw_mat.max(0))
    };

    match src {
        SourceModelResult::RawMesh { buffers, sections } => {
            let mapped_sections = sections
                .into_iter()
                .map(|s| IrMeshSection {
                    material_index: resolve_lod0_mat(s.material_index),
                    first_index: s.first_index,
                    index_count: s.index_count,
                })
                .collect();
            (mapped_sections, buffers)
        }
        SourceModelResult::MeshDesc {
            positions,
            normals,
            uvs,
            groups,
        } => {
            let prop_mats = props_material_infos(props);
            let slot_infos = if !prop_mats.is_empty() {
                prop_mats.as_slice()
            } else {
                tail_mat_infos
            };

            let mut buckets: BTreeMap<i32, Vec<u32>> = BTreeMap::new();
            for (pg_id, pg_name, tris) in groups {
                let mat_idx = pg_name
                    .as_deref()
                    .filter(|n| !n.is_empty() && *n != "None")
                    .and_then(|name| {
                        let matches = |slot: &str| slot.eq_ignore_ascii_case(name);
                        slot_infos
                            .iter()
                            .position(|info| {
                                info.imported_slot_name.as_deref().is_some_and(matches)
                            })
                            .or_else(|| {
                                slot_infos
                                    .iter()
                                    .position(|info| info.slot_name.as_deref().is_some_and(matches))
                            })
                            .map(|idx| idx as i32)
                    })
                    .unwrap_or_else(|| resolve_lod0_mat(pg_id));
                let entry = buckets.entry(mat_idx).or_default();
                for tri in tris {
                    entry.push(tri[0]);
                    entry.push(tri[1]);
                    entry.push(tri[2]);
                }
            }

            let mut indices = Vec::new();
            let mut sections = Vec::with_capacity(buckets.len());
            for (material_index, tris) in buckets {
                if tris.is_empty() {
                    continue;
                }
                let first_index = indices.len() as u32;
                let index_count = tris.len() as u32;
                indices.extend_from_slice(&tris);
                sections.push(IrMeshSection {
                    material_index,
                    first_index,
                    index_count,
                });
            }

            (
                sections,
                Buffers {
                    positions,
                    normals,
                    uvs,
                    indices,
                },
            )
        }
    }
}

fn try_read_cached_editor_render_data<'a>(
    r: &mut BinaryReader<'a>,
    ctx: &Ctx,
    files: &BulkFiles<'a>,
) -> Option<(Vec<IrMeshSection>, Buffers)> {
    if r.remaining() < 4 {
        return None;
    }
    if ctx.ue5 > 0 {
        // Editor UE5 FStaticMeshRenderData prepends MaterialIndexToImportIndex + Nanite size estimates.
        let n = r.read_i32().ok()?;
        let n = count(r, n, 4).ok()?;
        r.skip(n * 4 + 16).ok()?;
    }
    let lods = r.read_i32().ok()?;
    let lods = count(r, lods, 8).ok()?;
    for _ in 0..lods {
        let (sections, buffers, _) = read_lod_with_strip(r, ctx, files).ok()?;
        if let Some(b) = buffers.filter(|b| !b.positions.is_empty() && !b.indices.is_empty()) {
            return Some((sections, b));
        }
    }
    None
}

fn read_tarray_vec3(r: &mut BinaryReader) -> Result<Vec<[f32; 3]>> {
    let n = read_count(r, 12)?;
    let bytes = r.read_bytes(n * 12)?;
    Ok((0..n)
        .map(|i| {
            [
                f32_at(bytes, i * 12),
                f32_at(bytes, i * 12 + 4),
                f32_at(bytes, i * 12 + 8),
            ]
        })
        .collect())
}

fn read_tarray_vec2(r: &mut BinaryReader) -> Result<Vec<[f32; 2]>> {
    let n = read_count(r, 8)?;
    let bytes = r.read_bytes(n * 8)?;
    Ok((0..n)
        .map(|i| [f32_at(bytes, i * 8), f32_at(bytes, i * 8 + 4)])
        .collect())
}

fn read_tarray_i32(r: &mut BinaryReader) -> Result<Vec<i32>> {
    let n = read_count(r, 4)?;
    let bytes = r.read_bytes(n * 4)?;
    Ok((0..n)
        .map(|i| i32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()))
        .collect())
}

fn read_tarray_u32(r: &mut BinaryReader) -> Result<Vec<u32>> {
    let n = read_count(r, 4)?;
    let bytes = r.read_bytes(n * 4)?;
    Ok((0..n)
        .map(|i| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()))
        .collect())
}

/// Decodes `FRawMesh` (UE4.0–UE4.21) into material-grouped `IrMeshSection`s and `Buffers`.
fn parse_raw_mesh(bytes: &[u8]) -> Result<Option<(Vec<IrMeshSection>, Buffers)>> {
    let mut r = BinaryReader::new(bytes);
    let version = r.read_i32()?;
    let _licensee_version = r.read_i32()?;
    if !(0..=1).contains(&version) {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("unsupported FRawMesh version {version}"),
        });
    }

    let face_materials = read_tarray_i32(&mut r)?;
    let smooth_n = read_count(&mut r, 4)?;
    r.skip(smooth_n * 4)?; // FaceSmoothingMasks
    let vertex_positions = read_tarray_vec3(&mut r)?;
    let wedge_indices = read_tarray_u32(&mut r)?;
    let _tangent_x = read_tarray_vec3(&mut r)?;
    let _tangent_y = read_tarray_vec3(&mut r)?;
    let wedge_tangent_z = read_tarray_vec3(&mut r)?;
    let mut wedge_uv0 = Vec::new();
    for ch in 0..8 {
        let uvs = read_tarray_vec2(&mut r)?;
        if ch == 0 {
            wedge_uv0 = uvs;
        }
    }
    let color_n = read_count(&mut r, 4)?;
    r.skip(color_n * 4)?; // WedgeColors
    if version >= 1 {
        let mat_import_n = read_count(&mut r, 4)?;
        r.skip(mat_import_n * 4)?;
    }

    let num_faces = face_materials.len();
    if num_faces == 0 || vertex_positions.is_empty() || wedge_indices.len() < num_faces * 3 {
        return Ok(None);
    }

    let num_verts = vertex_positions.len();
    let num_wedges = num_faces * 3;
    let mut buckets: BTreeMap<i32, Vec<u32>> = BTreeMap::new();
    for (f, &mat_idx) in face_materials.iter().enumerate() {
        let b = f * 3;
        let wi = [wedge_indices[b], wedge_indices[b + 1], wedge_indices[b + 2]];
        if wi.iter().any(|&v| v as usize >= num_verts) {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!("FRawMesh wedge index out of bounds (verts={num_verts})"),
            });
        }
        let norm_mat = mat_idx.max(0);
        if norm_mat as usize >= MAX_MATERIAL_SLOTS {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!("FRawMesh FaceMaterialIndex {mat_idx} out of range"),
            });
        }
        let entry = buckets.entry(norm_mat).or_default();
        entry.push(b as u32);
        entry.push((b + 1) as u32);
        entry.push((b + 2) as u32);
    }

    let mut positions = Vec::with_capacity(num_wedges);
    let mut normals = Vec::with_capacity(num_wedges);
    let mut uvs = Vec::with_capacity(num_wedges);
    for (w, &wi_val) in wedge_indices.iter().enumerate().take(num_wedges) {
        let vi = wi_val as usize;
        let p = vertex_positions[vi];
        positions.push([
            if p[0].is_finite() { p[0] } else { 0.0 },
            if p[1].is_finite() { p[1] } else { 0.0 },
            if p[2].is_finite() { p[2] } else { 0.0 },
        ]);
        let raw_n = wedge_tangent_z.get(w).copied().unwrap_or([0.0; 3]);
        let n_len = (raw_n[0] * raw_n[0] + raw_n[1] * raw_n[1] + raw_n[2] * raw_n[2]).sqrt();
        if n_len > 1e-6 && n_len.is_finite() {
            normals.push([raw_n[0] / n_len, raw_n[1] / n_len, raw_n[2] / n_len]);
        } else {
            normals.push([0.0, 0.0, 1.0]);
        }
        let uv = wedge_uv0.get(w).copied().unwrap_or([0.0, 0.0]);
        uvs.push([
            if uv[0].is_finite() { uv[0] } else { 0.0 },
            if uv[1].is_finite() { uv[1] } else { 0.0 },
        ]);
    }

    let mut indices = Vec::with_capacity(num_wedges);
    let mut sections = Vec::with_capacity(buckets.len());
    for (material_index, face_indices) in buckets {
        if face_indices.is_empty() {
            continue;
        }
        let first_index = indices.len() as u32;
        let index_count = face_indices.len() as u32;
        indices.extend_from_slice(&face_indices);
        sections.push(IrMeshSection {
            material_index,
            first_index,
            index_count,
        });
    }

    Ok(Some((
        sections,
        Buffers {
            positions,
            normals,
            uvs,
            indices,
        },
    )))
}

struct BitArrayAlloc {
    num_bits: usize,
    words: Vec<u32>,
}

impl BitArrayAlloc {
    fn read(r: &mut BinaryReader) -> Result<Self> {
        let num_bits = read_count(r, 0)?;
        if num_bits > MAX_MD_ELEMENTS {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!(
                    "FMeshDescription BitArray num_bits {num_bits} exceeds limit {MAX_MD_ELEMENTS}"
                ),
            });
        }
        let word_count = num_bits.div_ceil(32);
        let bytes = r.read_bytes(word_count * 4)?;
        let words = (0..word_count)
            .map(|i| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()))
            .collect();
        Ok(Self { num_bits, words })
    }

    fn is_set(&self, idx: usize) -> bool {
        idx < self.num_bits && ((self.words[idx >> 5] >> (idx & 31)) & 1) != 0
    }

    fn iter_set(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.num_bits).filter(|&i| self.is_set(i))
    }
}

#[derive(Default)]
struct MeshDescAttrs {
    vec3s: HashMap<String, Vec<[f32; 3]>>,
    vec2s: HashMap<String, Vec<[f32; 2]>>,
    i32s: HashMap<String, (usize, Vec<i32>)>,
    names: HashMap<String, Vec<String>>,
}

fn read_md_fname_array(
    r: &mut BinaryReader,
    ctx: &Ctx,
    expected_elements: usize,
) -> Result<Vec<String>> {
    if fortnite_ver(ctx) < 257 {
        let n = read_count(r, 4)?;
        let mut out = Vec::with_capacity(n.min(65_536));
        for _ in 0..n {
            out.push(read_fstring_fixed(r)?);
        }
        return Ok(out);
    }

    let num_names = r.read_u32()? as usize;
    if num_names > expected_elements || num_names > 16_777_216 {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!(
                "FMeshDescription FName count {num_names} exceeds expected {expected_elements}"
            ),
        });
    }
    if num_names == 0 {
        return Ok(Vec::new());
    }
    let num_unique = r.read_u32()? as usize;
    if num_unique > 1_000_000 {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("FMeshDescription unique FName count {num_unique} too large"),
        });
    }
    let mut unique = Vec::with_capacity(num_unique.min(65_536));
    for _ in 0..num_unique {
        unique.push(read_fstring_fixed(r)?);
    }
    if num_unique == 0 {
        if num_names.saturating_mul(std::mem::size_of::<String>()) > MAX_FNAME_CLONED_BYTES {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!("FMeshDescription empty FName expansion {num_names} too large"),
            });
        }
        return Ok(vec![String::new(); num_names]);
    }
    if num_unique == 1 {
        let approx_bytes =
            num_names.saturating_mul(unique[0].len().max(std::mem::size_of::<String>()));
        if approx_bytes > MAX_FNAME_CLONED_BYTES {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!(
                    "FMeshDescription cloned FName expansion ({approx_bytes} bytes) exceeds limit"
                ),
            });
        }
        return Ok(vec![unique[0].clone(); num_names]);
    }
    if num_unique == num_names {
        let mut total_bytes = 0usize;
        for s in &unique {
            total_bytes = total_bytes
                .checked_add(s.len().max(std::mem::size_of::<String>()))
                .ok_or_else(|| ParseError::InvalidData {
                    offset: r.position(),
                    message: "FMeshDescription FName total bytes overflow".into(),
                })?;
            if total_bytes > MAX_FNAME_CLONED_BYTES {
                return Err(ParseError::InvalidData {
                    offset: r.position(),
                    message: format!(
                        "FMeshDescription FName total bytes ({total_bytes}) exceeds limit"
                    ),
                });
            }
        }
        return Ok(unique);
    }
    let idx_size = r.read_u8()?;
    let mut out = Vec::with_capacity(num_names.min(65_536));
    let mut total_bytes = 0usize;
    for _ in 0..num_names {
        let idx = match idx_size {
            0 => r.read_u8()? as usize,
            1 => r.read_u16()? as usize,
            2 => r.read_u32()? as usize,
            other => {
                return Err(ParseError::InvalidData {
                    offset: r.position(),
                    message: format!("unknown FMeshDescription FName index size {other}"),
                })
            }
        };
        let s = unique.get(idx).map(String::as_str).unwrap_or("");
        total_bytes = total_bytes
            .checked_add(s.len().max(std::mem::size_of::<String>()))
            .ok_or_else(|| ParseError::InvalidData {
                offset: r.position(),
                message: "FMeshDescription cloned FName total bytes overflow".into(),
            })?;
        if total_bytes > MAX_FNAME_CLONED_BYTES {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!(
                    "FMeshDescription cloned FName expansion ({total_bytes} bytes) exceeds limit"
                ),
            });
        }
        out.push(s.to_owned());
    }
    Ok(out)
}

fn skip_md_attribute_default(r: &mut BinaryReader, attr_type: u32, ctx: &Ctx) -> Result<()> {
    match attr_type {
        0 => r.skip(16),
        1 => r.skip(12),
        2 => r.skip(8),
        3..=5 => r.skip(4), // float, i32, bool32
        6 => {
            let _ = read_fstring_fixed(r)?;
            Ok(())
        }
        7 => r.skip(if ctx.lwc() { 80 } else { 40 }),
        other => Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("unknown FMeshDescription attribute type {other}"),
        }),
    }
}

fn read_md_attribute_set(
    r: &mut BinaryReader,
    ctx: &Ctx,
    is_new_format: bool,
) -> Result<MeshDescAttrs> {
    let mut out = MeshDescAttrs::default();
    let ed_ver = editor_ver(ctx);
    let rel_ver = release_ver(ctx);
    let fn_ver = fortnite_ver(ctx);

    if !is_new_format && ed_ver < 26 {
        // Legacy pre-4.22 attribute serialization (7 typed maps).
        let num_types = r.read_i32()?;
        if num_types != 7 {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!("expected 7 legacy attribute types, got {num_types}"),
            });
        }
        for attr_type in 0..7u32 {
            let _num_elems = r.read_i32()?;
            let map_count = read_count(r, 4)?;
            for _ in 0..map_count {
                let name = read_fstring_fixed(r)?.trim().to_string();
                let entry_elems = r.read_i32()?;
                if entry_elems < 0 {
                    return Err(ParseError::InvalidData {
                        offset: r.position(),
                        message: format!(
                            "negative FMeshDescription attribute EntryNumElements {entry_elems}"
                        ),
                    });
                }
                let num_channels = read_count(r, 4)?;
                read_md_channels(
                    r,
                    ctx,
                    &name,
                    attr_type,
                    1,
                    entry_elems as usize,
                    num_channels,
                    false,
                    rel_ver,
                    fn_ver,
                    &mut out,
                )?;
                skip_md_attribute_default(r, attr_type, ctx)?;
                r.skip(4)?; // Flags
            }
        }
        return Ok(out);
    }

    let _num_elements = r.read_i32()?;
    let map_count = read_count(r, 8)?;
    for _ in 0..map_count {
        let name = read_fstring_fixed(r)?.trim().to_string();
        let attr_type = r.read_u32()?;
        let extent = if is_new_format { r.read_u32()? } else { 1 };
        let entry_num_elems = r.read_i32()?;
        if entry_num_elems < 0 {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!(
                    "negative FMeshDescription attribute EntryNumElements {entry_num_elems}"
                ),
            });
        }
        let num_channels = read_count(r, 4)?;
        read_md_channels(
            r,
            ctx,
            &name,
            attr_type,
            extent as usize,
            entry_num_elems as usize,
            num_channels,
            is_new_format,
            rel_ver,
            fn_ver,
            &mut out,
        )?;
        skip_md_attribute_default(r, attr_type, ctx)?;
        r.skip(4)?; // Flags
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn read_md_channels(
    r: &mut BinaryReader,
    ctx: &Ctx,
    name: &str,
    attr_type: u32,
    extent: usize,
    entry_num_elems: usize,
    num_channels: usize,
    is_new_format: bool,
    rel_ver: i32,
    fn_ver: i32,
    out: &mut MeshDescAttrs,
) -> Result<()> {
    let use_bulk = is_new_format || rel_ver >= 17;
    for ch in 0..num_channels {
        let ch_extent = if is_new_format {
            r.read_u32()? as usize
        } else {
            extent
        };
        match attr_type {
            6 => {
                // FName (note: in new format, read_md_fname_array checks fortnite_ver)
                let expected_elements = entry_num_elems.saturating_mul(ch_extent);
                let vals = if is_new_format || rel_ver >= 17 {
                    read_md_fname_array(r, ctx, expected_elements)?
                } else {
                    let n = read_count(r, 4)?;
                    let mut v = Vec::with_capacity(n.min(65_536));
                    for _ in 0..n {
                        v.push(read_fstring_fixed(r)?);
                    }
                    v
                };
                if ch == 0 {
                    out.names.insert(name.to_string(), vals);
                }
            }
            7 => {
                // FTransform
                if (is_new_format || rel_ver >= 17) && fn_ver < 133 {
                    let _ = bulk_array(r)?;
                } else {
                    let elem_sz = if ctx.lwc() { 80 } else { 40 };
                    let n = read_count(r, elem_sz)?;
                    r.skip(n * elem_sz)?;
                }
            }
            0..=5 => {
                let elem_sz = match attr_type {
                    0 => 16,
                    1 => 12,
                    2 => 8,
                    3 | 4 => 4,
                    5 => 1,
                    _ => unreachable!(),
                };
                let (actual_sz, cnt, bytes) = if use_bulk {
                    bulk_array(r)?
                } else {
                    let cnt = read_count(r, elem_sz)?;
                    let b = r.read_bytes(cnt * elem_sz)?;
                    (elem_sz, cnt, b)
                };
                if ch == 0 && cnt > 0 && actual_sz == elem_sz {
                    match attr_type {
                        1 => {
                            let vals = (0..cnt)
                                .map(|i| {
                                    [
                                        f32_at(bytes, i * 12),
                                        f32_at(bytes, i * 12 + 4),
                                        f32_at(bytes, i * 12 + 8),
                                    ]
                                })
                                .collect();
                            out.vec3s.insert(name.to_string(), vals);
                        }
                        2 => {
                            let vals = (0..cnt)
                                .map(|i| [f32_at(bytes, i * 8), f32_at(bytes, i * 8 + 4)])
                                .collect();
                            out.vec2s.insert(name.to_string(), vals);
                        }
                        4 => {
                            let vals = (0..cnt)
                                .map(|i| {
                                    i32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap())
                                })
                                .collect();
                            out.i32s.insert(name.to_string(), (ch_extent.max(1), vals));
                        }
                        _ => {}
                    }
                }
            }
            other => {
                return Err(ParseError::InvalidData {
                    offset: r.position(),
                    message: format!("unknown FMeshDescription attribute type {other}"),
                })
            }
        }
    }
    Ok(())
}

fn parse_mesh_description(bytes: &[u8], ctx: &Ctx) -> Result<Option<SourceModelResult>> {
    let mut r = BinaryReader::new(bytes);
    // Exact `== 31` (not `>= 31`) matches UE5.8 `Runtime/Core/Public/UObject/ReleaseObjectVersion.h:107`
    // (`MeshDescriptionNewFormat`) and `MeshAttributeArray.cpp:17-18`: 31 was a temporary UE5
    // snapshot enum value while UE4.27 (`>= 32`) still uses the legacy format.
    let is_new_format = release_ver(ctx) == 31 || ue5_main_ver(ctx) >= 4;
    if is_new_format {
        parse_mesh_description_new(&mut r, ctx)
    } else {
        parse_mesh_description_legacy(&mut r, ctx)
    }
}

fn parse_mesh_description_new(
    r: &mut BinaryReader,
    ctx: &Ctx,
) -> Result<Option<SourceModelResult>> {
    let elem_type_count = read_count(r, 4)?;
    let mut vert_alloc: Option<BitArrayAlloc> = None;
    let mut vert_attrs = MeshDescAttrs::default();
    let mut vi_alloc: Option<BitArrayAlloc> = None;
    let mut vi_attrs = MeshDescAttrs::default();
    let mut tri_alloc: Option<BitArrayAlloc> = None;
    let mut tri_attrs = MeshDescAttrs::default();
    let mut pg_alloc: Option<BitArrayAlloc> = None;
    let mut pg_attrs = MeshDescAttrs::default();

    for _ in 0..elem_type_count {
        let type_name = read_fstring_fixed(r)?;
        let channel_count = read_count(r, 8)?;
        for ch in 0..channel_count {
            let alloc = BitArrayAlloc::read(r)?;
            let _num_holes = r.read_i32()?;
            let attrs = read_md_attribute_set(r, ctx, true)?;
            if ch == 0 {
                match type_name.as_str() {
                    "Vertices" => {
                        vert_alloc = Some(alloc);
                        vert_attrs = attrs;
                    }
                    "VertexInstances" => {
                        vi_alloc = Some(alloc);
                        vi_attrs = attrs;
                    }
                    "Triangles" => {
                        tri_alloc = Some(alloc);
                        tri_attrs = attrs;
                    }
                    "PolygonGroups" => {
                        pg_alloc = Some(alloc);
                        pg_attrs = attrs;
                    }
                    _ => {}
                }
            }
        }
    }

    let (Some(vert_alloc), Some(vi_alloc), Some(tri_alloc)) = (vert_alloc, vi_alloc, tri_alloc)
    else {
        return Ok(None);
    };
    let Some(v_positions) = vert_attrs.vec3s.get("Position") else {
        return Ok(None);
    };
    let Some((_, vi_vertex_indices)) = vi_attrs.i32s.get("VertexIndex") else {
        return Ok(None);
    };
    let Some((tri_vi_extent, tri_vis)) = tri_attrs.i32s.get("VertexInstanceIndex") else {
        return Ok(None);
    };
    if *tri_vi_extent != 3 {
        return Ok(None);
    }

    let vi_normals = vi_attrs.vec3s.get("Normal");
    let vi_uvs = vi_attrs.vec2s.get("TextureCoordinate");
    let tri_pgs = tri_attrs.i32s.get("PolygonGroupIndex").map(|(_, v)| v);
    let pg_names = pg_attrs.names.get("ImportedMaterialSlotName");

    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut vi_to_out: HashMap<usize, u32> = HashMap::new();
    let mut group_tris: BTreeMap<i32, Vec<[u32; 3]>> = BTreeMap::new();

    for tri_id in tri_alloc.iter_set() {
        let base = tri_id * 3;
        if base + 2 >= tri_vis.len() {
            continue;
        }
        let raw_vis = [tri_vis[base], tri_vis[base + 1], tri_vis[base + 2]];
        let mut out_tri = [0u32; 3];
        let mut valid = true;
        for (k, &vi_raw) in raw_vis.iter().enumerate() {
            if vi_raw < 0 || !vi_alloc.is_set(vi_raw as usize) {
                valid = false;
                break;
            }
            let vi = vi_raw as usize;
            let vert_id_raw = *vi_vertex_indices.get(vi).unwrap_or(&-1);
            if vert_id_raw < 0 || !vert_alloc.is_set(vert_id_raw as usize) {
                valid = false;
                break;
            }
            let vert_id = vert_id_raw as usize;
            let Some(&pos) = v_positions.get(vert_id) else {
                valid = false;
                break;
            };
            let out_idx = *vi_to_out.entry(vi).or_insert_with(|| {
                let idx = positions.len() as u32;
                positions.push([
                    if pos[0].is_finite() { pos[0] } else { 0.0 },
                    if pos[1].is_finite() { pos[1] } else { 0.0 },
                    if pos[2].is_finite() { pos[2] } else { 0.0 },
                ]);
                let raw_n = vi_normals
                    .and_then(|arr| arr.get(vi).copied())
                    .unwrap_or([0.0; 3]);
                let n_len =
                    (raw_n[0] * raw_n[0] + raw_n[1] * raw_n[1] + raw_n[2] * raw_n[2]).sqrt();
                if n_len > 1e-6 && n_len.is_finite() {
                    normals.push([raw_n[0] / n_len, raw_n[1] / n_len, raw_n[2] / n_len]);
                } else {
                    normals.push([0.0, 0.0, 1.0]);
                }
                let uv = vi_uvs
                    .and_then(|arr| arr.get(vi).copied())
                    .unwrap_or([0.0, 0.0]);
                uvs.push([
                    if uv[0].is_finite() { uv[0] } else { 0.0 },
                    if uv[1].is_finite() { uv[1] } else { 0.0 },
                ]);
                idx
            });
            out_tri[k] = out_idx;
        }
        if !valid {
            continue;
        }
        let pg_id = tri_pgs
            .and_then(|arr| arr.get(tri_id).copied())
            .unwrap_or(0);
        if pg_id < 0 || pg_id as usize >= MAX_MATERIAL_SLOTS {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!("FMeshDescription PolygonGroupIndex {pg_id} out of range"),
            });
        }
        group_tris.entry(pg_id).or_default().push(out_tri);
    }

    if positions.is_empty() || group_tris.is_empty() {
        return Ok(None);
    }

    let groups = group_tris
        .into_iter()
        .map(|(pg_id, tris)| {
            let pg_name = pg_names
                .filter(|_| pg_alloc.as_ref().is_some_and(|a| a.is_set(pg_id as usize)))
                .and_then(|arr| arr.get(pg_id as usize).cloned());
            (pg_id, pg_name, tris)
        })
        .collect();

    Ok(Some(SourceModelResult::MeshDesc {
        positions,
        normals,
        uvs,
        groups,
    }))
}

fn parse_mesh_description_legacy(
    r: &mut BinaryReader,
    ctx: &Ctx,
) -> Result<Option<SourceModelResult>> {
    let ed_ver = editor_ver(ctx);
    let rel_ver = release_ver(ctx);

    // 1. VertexArray
    let vert_alloc = BitArrayAlloc::read(r)?;
    for _ in vert_alloc.iter_set() {
        if rel_ver < 17 {
            let _ = read_tarray_i32(r)?; // VertexInstanceIDs
            let _ = read_tarray_i32(r)?; // ConnectedEdgeIDs
        }
    }

    // 2. VertexInstanceArray
    let vi_alloc = BitArrayAlloc::read(r)?;
    let mut vi_to_vert = vec![-1i32; vi_alloc.num_bits];
    for vi_id in vi_alloc.iter_set() {
        vi_to_vert[vi_id] = r.read_i32()?;
        if rel_ver < 17 {
            let _ = read_tarray_i32(r)?; // ConnectedPolygons_DISCARD
        }
    }

    // 3. EdgeArray
    let edge_alloc = BitArrayAlloc::read(r)?;
    for _ in edge_alloc.iter_set() {
        r.skip(8)?; // VertexIDs[2]
        if rel_ver < 17 {
            let _ = read_tarray_i32(r)?; // ConnectedPolygons_DISCARD
        }
    }

    // 4. PolygonArray
    let poly_alloc = BitArrayAlloc::read(r)?;
    let mut poly_vis_map = BTreeMap::new();
    let mut poly_pg_map: HashMap<usize, i32> = HashMap::new();
    for poly_id in poly_alloc.iter_set() {
        let poly_vis = read_tarray_i32(r)?;
        if ed_ver < 30 {
            let hole_count = read_count(r, 4)?;
            for _ in 0..hole_count {
                let _ = read_tarray_i32(r)?;
            }
        }
        let mut stored = Vec::new();
        if rel_ver < 17 {
            let count = read_count(r, 12)?;
            if poly_vis.len() > 3 && ed_ver < 35 {
                for _ in 0..count {
                    stored.push([r.read_i32()?, r.read_i32()?, r.read_i32()?]);
                }
            } else {
                r.skip(count * 12)?;
            }
        }
        let pg_id = r.read_i32()?;
        poly_vis_map.insert(poly_id, (poly_vis, stored));
        poly_pg_map.insert(poly_id, pg_id);
    }

    // 5. PolygonGroupArray
    let pg_alloc = BitArrayAlloc::read(r)?;
    for _ in pg_alloc.iter_set() {
        if rel_ver < 17 {
            let _ = read_tarray_i32(r)?; // Polygons
        }
    }

    // 6. 5 TAttributesSets (Vertex, VertexInstance, Edge, Polygon, PolygonGroup)
    let vert_attrs = read_md_attribute_set(r, ctx, false)?;
    let vi_attrs = read_md_attribute_set(r, ctx, false)?;
    let _edge_attrs = read_md_attribute_set(r, ctx, false)?;
    let _poly_attrs = read_md_attribute_set(r, ctx, false)?;
    let pg_attrs = read_md_attribute_set(r, ctx, false)?;

    // 7. TriangleArray + TriangleAttributesSet (UE4.24+ ed_ver >= 35)
    let mut raw_tris: Vec<([i32; 3], i32)> = Vec::new();
    if ed_ver >= 35 {
        let tri_alloc = BitArrayAlloc::read(r)?;
        for _ in tri_alloc.iter_set() {
            let v0 = r.read_i32()?;
            let v1 = r.read_i32()?;
            let v2 = r.read_i32()?;
            let poly_id = r.read_i32()?;
            let pg_id = poly_pg_map.get(&(poly_id as usize)).copied().unwrap_or(0);
            raw_tris.push(([v0, v1, v2], pg_id));
        }
        let _tri_attrs = read_md_attribute_set(r, ctx, false)?;
    } else {
        for (poly_id, (poly_vis, stored)) in &poly_vis_map {
            if poly_vis.len() < 3 {
                continue;
            }
            let pg_id = poly_pg_map.get(poly_id).copied().unwrap_or(0);
            if !stored.is_empty() {
                raw_tris.extend(stored.iter().map(|&tri| (tri, pg_id)));
                continue;
            }
            for k in 1..(poly_vis.len() - 1) {
                raw_tris.push(([poly_vis[0], poly_vis[k], poly_vis[k + 1]], pg_id));
            }
        }
    }

    let Some(v_positions) = vert_attrs.vec3s.get("Position") else {
        return Ok(None);
    };
    let vi_normals = vi_attrs.vec3s.get("Normal");
    let vi_uvs = vi_attrs.vec2s.get("TextureCoordinate");
    let pg_names = pg_attrs.names.get("ImportedMaterialSlotName");

    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut vi_to_out: HashMap<usize, u32> = HashMap::new();
    let mut group_tris: BTreeMap<i32, Vec<[u32; 3]>> = BTreeMap::new();

    for (raw_vis, pg_id) in raw_tris {
        let mut out_tri = [0u32; 3];
        let mut valid = true;
        for (k, &vi_raw) in raw_vis.iter().enumerate() {
            if vi_raw < 0 || !vi_alloc.is_set(vi_raw as usize) {
                valid = false;
                break;
            }
            let vi = vi_raw as usize;
            let vert_id_raw = *vi_to_vert.get(vi).unwrap_or(&-1);
            if vert_id_raw < 0 || !vert_alloc.is_set(vert_id_raw as usize) {
                valid = false;
                break;
            }
            let vert_id = vert_id_raw as usize;
            let Some(&pos) = v_positions.get(vert_id) else {
                valid = false;
                break;
            };
            let out_idx = *vi_to_out.entry(vi).or_insert_with(|| {
                let idx = positions.len() as u32;
                positions.push([
                    if pos[0].is_finite() { pos[0] } else { 0.0 },
                    if pos[1].is_finite() { pos[1] } else { 0.0 },
                    if pos[2].is_finite() { pos[2] } else { 0.0 },
                ]);
                let raw_n = vi_normals
                    .and_then(|arr| arr.get(vi).copied())
                    .unwrap_or([0.0; 3]);
                let n_len =
                    (raw_n[0] * raw_n[0] + raw_n[1] * raw_n[1] + raw_n[2] * raw_n[2]).sqrt();
                if n_len > 1e-6 && n_len.is_finite() {
                    normals.push([raw_n[0] / n_len, raw_n[1] / n_len, raw_n[2] / n_len]);
                } else {
                    normals.push([0.0, 0.0, 1.0]);
                }
                let uv = vi_uvs
                    .and_then(|arr| arr.get(vi).copied())
                    .unwrap_or([0.0, 0.0]);
                uvs.push([
                    if uv[0].is_finite() { uv[0] } else { 0.0 },
                    if uv[1].is_finite() { uv[1] } else { 0.0 },
                ]);
                idx
            });
            out_tri[k] = out_idx;
        }
        if !valid {
            continue;
        }
        if pg_id < 0 || pg_id as usize >= MAX_MATERIAL_SLOTS {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!("FMeshDescription PolygonGroupID {pg_id} out of range"),
            });
        }
        group_tris.entry(pg_id).or_default().push(out_tri);
    }

    if positions.is_empty() || group_tris.is_empty() {
        return Ok(None);
    }

    let groups = group_tris
        .into_iter()
        .map(|(pg_id, tris)| {
            let pg_name = pg_names
                .filter(|_| pg_alloc.is_set(pg_id as usize))
                .and_then(|arr| arr.get(pg_id as usize).cloned());
            (pg_id, pg_name, tris)
        })
        .collect();

    Ok(Some(SourceModelResult::MeshDesc {
        positions,
        normals,
        uvs,
        groups,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::BinaryWriter;

    fn static_package(version: i32) -> Package {
        let mut pkg = Package::parse(&crate::package::fixtures::minimal_ue4_5_package(
            -7,
            version,
            0,
            "StaticMesh",
            "SM_Test",
        ))
        .unwrap();
        pkg.names[0].name = "None".into();
        pkg
    }

    fn cooked_header(lods: i32) -> BinaryWriter {
        let mut w = BinaryWriter::new();
        w.write_bytes(&[0; 12]); // None, no GUID
        w.write_bytes(&[1, 0]);
        w.write_bool32(true);
        w.write_bytes(&[0; 28]); // BodySetup, NavCollision, LightingGuid, no sockets
        w.write_i32(lods);
        w
    }

    // Minimal UE4.18 or UE4.27 render buffers, without tangents or colors.
    fn write_lod(w: &mut BinaryWriter, legacy: bool, wide: bool, indices: &[u32]) {
        w.write_bytes(&[1, 12]);
        w.write_i32(i32::from(!indices.is_empty()));
        if !indices.is_empty() {
            w.write_bytes(&[0; 8]);
            w.write_i32(1); // one triangle
            w.write_bytes(&[0; 16]);
            if !legacy {
                w.write_bytes(&[0; 8]);
            }
        }
        w.write_f32(0.);
        if !legacy {
            w.write_bool32(false);
            w.write_bool32(true);
            w.write_bytes(&[1, 12]);
        }
        for v in [12, 3, 12, 3] {
            w.write_i32(v);
        }
        w.write_bytes(&[0; 36]);
        w.write_bytes(&[2, 0]);
        if legacy {
            w.write_i32(0);
        }
        w.write_bytes(&[0; 16 + 10]); // static vertex header and colors
        w.write_bool32(wide);
        w.write_i32(if wide { 4 } else { 2 });
        w.write_i32(indices.len() as i32);
        for &i in indices {
            if wide {
                w.write_u32(i);
            } else {
                w.write_u16(i as u16);
            }
        }
        if !legacy {
            w.write_i32(0);
        }
    }

    #[test]
    fn stripped_legacy_lod_keeps_tail_materials() {
        let pkg = static_package(514);
        let mut w = cooked_header(2);
        w.write_bytes(&[1, 2]);
        w.write_bytes(&[0; 8]); // no sections, MaxDeviation
        write_lod(&mut w, true, false, &[0, 1, 2]);
        w.write_bytes(&[0; 12 + 24]); // depth indices and two samplers
        w.write_bytes(&[2, 0]); // stripped distance field
        w.write_bytes(&[0; 68]); // bounds, lighting, screen sizes, no SpeedTree
        w.write_i32(1);
        w.write_i32(-1);
        w.write_bytes(&[0; 32]);
        let mesh = read_static_mesh(&pkg, &pkg.exports[0], &w.into_bytes(), None).unwrap();
        assert_eq!(mesh.indices, [0, 1, 2]);
        assert_eq!(mesh.materials[0].texture_ref, -1);
    }

    #[test]
    fn position_only_lod_yields_to_drawable_lod() {
        let pkg = static_package(522);
        for lods in [1, 2] {
            let mut w = cooked_header(lods);
            write_lod(&mut w, false, false, &[]);
            w.write_bytes(&[0; 16 + 12 + 12]); // depth buffer, sampler, buffer sizes
            if lods == 2 {
                write_lod(&mut w, false, false, &[0, 1, 2]);
            }
            let result = read_static_mesh(&pkg, &pkg.exports[0], &w.into_bytes(), None);
            if lods == 1 {
                assert!(matches!(result, Err(ParseError::Unsupported(_))));
            } else {
                assert_eq!(result.unwrap().indices, [0, 1, 2]);
            }
        }
    }

    #[test]
    fn static_rejects_bad_vertex_indices() {
        let pkg = static_package(522);
        for wide in [false, true] {
            let mut w = cooked_header(1);
            write_lod(&mut w, false, wide, &[0, 1, 3]);
            assert!(
                matches!(read_static_mesh(&pkg, &pkg.exports[0], &w.into_bytes(), None),
                Err(ParseError::InvalidData {message,..}) if message.contains("3 vertices"))
            );
        }
    }

    #[test]
    fn static_rejects_short_section() {
        let pkg = static_package(522);
        let mut w = cooked_header(1);
        write_lod(&mut w, false, false, &[0, 1]);
        assert!(
            matches!(read_static_mesh(&pkg, &pkg.exports[0], &w.into_bytes(), None),
            Err(ParseError::InvalidData {message,..}) if message.contains("section range"))
        );
    }

    #[test]
    fn imported_name_wins_over_display_name() {
        let slot = |name: &str, imported: &str| StaticMaterialInfo {
            mat_ref: 0,
            slot_name: Some(name.into()),
            imported_slot_name: Some(imported.into()),
        };
        let slots = [slot("SlotHero", "SlotTrim"), slot("Other", "slothero")];
        let src = SourceModelResult::MeshDesc {
            positions: vec![[0.; 3]; 3],
            normals: vec![],
            uvs: vec![],
            groups: vec![(0, Some("SlotHero".into()), vec![[0, 1, 2]])],
        };
        let (sections, _) = finalize_source_model(src, &Props::default(), &HashMap::new(), &slots);
        assert_eq!(sections[0].material_index, 1);
    }

    #[test]
    fn legacy_polygon_uses_stored_diagonal() {
        let mut pkg = static_package(517);
        pkg.header
            .custom_versions
            .push(crate::package::CustomVersion {
                key: crate::package::primitives::FGuid {
                    a: 0x9C54D522,
                    b: 0xA8264FBE,
                    c: 0x94210746,
                    d: 0x61B482D0,
                },
                version: 16,
            });
        let mut w = BinaryWriter::new();
        w.write_i32(4);
        w.write_u32(15);
        w.write_bytes(&[0; 32]); // four vertices, empty adjacency arrays
        w.write_i32(4);
        w.write_u32(15);
        for i in 0..4 {
            w.write_i32(i);
            w.write_i32(0);
        }
        w.write_i32(0); // no edges
        for v in [1, 1, 4, 0, 1, 2, 3, 0, 2, 0, 1, 3, 1, 2, 3, 0] {
            w.write_i32(v);
        } // quad split along 1-3
        for v in [1, 1, 0] {
            w.write_i32(v);
        } // polygon group
        w.write_i32(4);
        w.write_i32(1);
        crate::package::primitives::write_fstring_fixed(&mut w, "Position");
        for v in [1, 4, 1, 4] {
            w.write_i32(v);
        }
        for i in 0..4 {
            w.write_f32(i as f32);
            w.write_bytes(&[0; 8]);
        }
        w.write_bytes(&[0; 16 + 4 * 8]); // default, flags and remaining empty attribute sets
        let ctx = Ctx::new(&pkg).unwrap();
        let src = parse_mesh_description(&w.into_bytes(), &ctx)
            .unwrap()
            .unwrap();
        let (_, b) = finalize_source_model(src, &Props::default(), &HashMap::new(), &[]);
        let order: Vec<_> = b
            .indices
            .iter()
            .map(|&i| b.positions[i as usize][0] as i32)
            .collect();
        assert_eq!(order, [0, 1, 3, 1, 2, 3]);
    }

    #[test]
    fn tail_material_slots_keep_exports_and_holes() {
        let refs = [1, 2, 0, i32::MIN, -1].map(|raw| material_ref(raw, 1, 1));
        assert_eq!(refs, [1, 0, 0, 0, -1]);
    }

    #[test]
    fn read_positions_rejects_mismatched_stride_when_header_vertex_count_is_zero() {
        let mut w = BinaryWriter::new();
        w.write_i32(12); // Stride
        w.write_i32(0); // n = 0
        w.write_i32(4); // bulk element size = 4 (!= 12)
        w.write_i32(4); // bulk count = 4
        w.write_bytes(&[0u8; 16]);
        let bytes = w.into_bytes();
        let mut r = BinaryReader::new(&bytes);
        assert!(read_positions(&mut r).is_err());
    }
}
