// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE5 Nanite static mesh decoding (`Nanite::FResources`, `FFixupChunk`,
//! `FPageDiskHeader`, `FClusterDiskHeader`, SOA `FPackedCluster`, UE5.0–5.3
//! bitstream + `FUVRange_Old` and UE5.4+ `LMHStreamReader` + `FUVRange`).
//!
//! Reference: UE5 `NaniteResources.cpp`, `NaniteEncode.cpp`,
//! `NaniteTranscode.usf`, and CUE4Parse `Nanite/*`.

use std::collections::{BTreeMap, HashSet, VecDeque};

use super::bulk::{read_bulk_status, BulkFiles, BulkPayload};
use super::props::Ctx;
use super::static_mesh::{read_count, Buffers};
use crate::assets::ue3::mesh::half_to_f32;
use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};
use crate::ir::IrMeshSection;

const NANITE_MAX_CLUSTER_TRIANGLES: usize = 128;
const NANITE_MAX_CLUSTER_VERTICES: usize = 256;
const NANITE_MAX_CLUSTERS_PER_PAGE: usize = 256;
const NANITE_MAX_UVS: usize = 4;
const NANITE_MAX_PAGES: usize = 65_536;
const NANITE_MAX_TOTAL_CLUSTERS: usize = 262_144;
const NANITE_MAX_TOTAL_VERTICES: usize = 16_777_216;
const NANITE_MAX_TOTAL_DEP_EDGES: usize = 4_194_304;
const NANITE_RESOURCE_FLAG_STREAMING_DATA_IN_DDC: u32 = 0x02;
const NANITE_VERTEX_COLOR_MODE_VARIABLE: u32 = 1;
const NANITE_FIXUP_MAGIC: u16 = 0x464E; // "NF"

#[derive(Debug, Clone, Copy)]
struct PageStreamingState {
    bulk_offset: u32,
    bulk_size: u32,
    #[allow(dead_code)]
    page_size: u32,
    dependencies_start: u32,
    dependencies_num: u32,
}

#[derive(Debug, Clone, Copy)]
struct PageDiskHeader {
    num_vertex_refs: u32,
    strip_bitmask_offset: u32,
    vertex_ref_bitmask_offset: u32,
}

#[derive(Debug, Clone, Copy)]
struct ClusterDiskHeader {
    decode_info_offset: u32,
    index_data_offset: u32,
    page_cluster_map_offset: u32,
    vertex_ref_data_offset: u32,
    // UE5.4+ LMH streams
    low_bytes_offset: u32,
    mid_bytes_offset: u32,
    high_bytes_offset: u32,
    // UE5.0-5.3 bitstreams
    position_data_offset: u32,
    attribute_data_offset: u32,
    num_vertex_refs: u32,
    num_prev_ref_vertices_before_dwords: u32,
    num_prev_new_vertices_before_dwords: u32,
}

#[derive(Debug, Clone, Copy)]
struct ClusterHeader {
    num_verts: usize,
    num_tris: usize,
    color_min: [u8; 4],
    color_bits: [u32; 4],
    pos_start: [i32; 3],
    pos_scale: f32,
    pos_bits: [u32; 3],
    normal_precision: u32,
    tangent_precision: u32,
    edge_length: f32,
    bits_per_attribute: u32,
    decode_info_offset: u32,
    b_has_tangents: bool,
    b_has_curve_radius: bool,
    curve_radius_bits: u32,
    num_uvs: usize,
    color_mode: u32,
    uv_bit_offsets: u32,
    material_encoding: u32,
    b_voxel: bool,
}

#[derive(Debug, Clone, Copy)]
enum UvRange {
    Old {
        min: [i32; 2],
        gap_start: [u32; 2],
        gap_length: [u32; 2],
        precision: i32,
    },
    New {
        min: [u32; 2],
        num_bits: [u32; 2],
        bytes_per_value: usize,
    },
}

#[derive(Debug, Clone)]
struct NaniteVertex {
    raw_pos: [i32; 3],
    pos: [f32; 3],
    normal: [f32; 3],
    uvs: [[f32; 2]; NANITE_MAX_UVS],
}

impl Default for NaniteVertex {
    fn default() -> Self {
        Self {
            raw_pos: [0; 3],
            pos: [0.0; 3],
            normal: [0.0, 0.0, 1.0],
            uvs: [[0.0; 2]; NANITE_MAX_UVS],
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct MaterialRange {
    tri_start: usize,
    tri_length: usize,
    material_index: i32,
}

struct DecodedCluster {
    header: ClusterHeader,
    disk_header: ClusterDiskHeader,
    vertices: Vec<NaniteVertex>,
    triangles: Vec<[u32; 3]>,
    material_ranges: Vec<MaterialRange>,
    group_ref_to_vertex: Vec<usize>,
    group_non_ref_to_vertex: Vec<usize>,
}

struct ParsedPage<'a> {
    bytes: &'a [u8],
    page_disk_header_offset: usize,
    page_disk_header: PageDiskHeader,
    dependencies_start: u32,
    dependencies_num: u32,
    clusters: Vec<DecodedCluster>,
}

/// Parses UE5 `Nanite::FResources` and decodes leaf (`EdgeLength < 0.0`)
/// clusters into `(sections, Buffers)` when Nanite pages are present.
/// Returns `Ok(None)` when Nanite data is stripped or empty.
pub(crate) fn read_nanite_resources<'a>(
    r: &mut BinaryReader<'a>,
    ctx: &Ctx,
    files: &BulkFiles<'a>,
) -> Result<Option<(Vec<IrMeshSection>, Buffers)>> {
    let strip = r.read_bytes(2)?;
    if strip[0] & 2 != 0 {
        return Ok(None);
    }

    let resource_flags = r.read_u32()?;
    let streamable_payload = if resource_flags & NANITE_RESOURCE_FLAG_STREAMING_DATA_IN_DDC == 0 {
        read_bulk_status(r, files)?
    } else {
        BulkPayload::Empty
    };

    let root_len = read_count(r, 1)?;
    let root_data = r.read_bytes(root_len)?;

    let state_count = read_count(r, 16)?;
    if state_count > NANITE_MAX_PAGES {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("Nanite PageStreamingStates count {state_count} exceeds limit"),
        });
    }
    let mut states = Vec::with_capacity(state_count);
    for _ in 0..state_count {
        let bulk_offset = r.read_u32()?;
        let bulk_size = r.read_u32()?;
        let page_size = r.read_u32()?;
        let dependencies_start = r.read_u32()?;
        let dependencies_num = if ctx.at_least(5, 3) {
            let n = r.read_u16()? as u32;
            let _max_hierarchy_depth = r.read_u8()?;
            let _flags = r.read_u8()?;
            n
        } else if ctx.ue5 >= 1004 {
            let n = r.read_u32()?;
            let _flags = r.read_u32()?;
            n
        } else {
            r.read_u32()?
        };
        states.push(PageStreamingState {
            bulk_offset,
            bulk_size,
            page_size,
            dependencies_start,
            dependencies_num,
        });
    }

    let node_count = read_count(r, 4)?;
    let slice_misc2_bytes = if ctx.at_least(5, 8) {
        12usize
    } else if ctx.at_least(5, 7) {
        8usize
    } else {
        4usize
    };
    let node_bytes = (16 + 12 + 4 + 12 + 4 + slice_misc2_bytes) * 4;
    r.skip(
        node_count
            .checked_mul(node_bytes)
            .ok_or_else(|| ParseError::InvalidData {
                offset: r.position(),
                message: "Nanite HierarchyNodes byte size overflow".into(),
            })?,
    )?;

    let root_offsets_count = read_count(r, 4)?;
    r.skip(root_offsets_count * 4)?;

    let dep_elem_size = if ctx.at_least(5, 7) { 2 } else { 4 };
    let dep_count = read_count(r, dep_elem_size)?;
    let mut page_dependencies = Vec::with_capacity(dep_count);
    for _ in 0..dep_count {
        let dep = if ctx.at_least(5, 7) {
            r.read_u16()? as u32
        } else {
            r.read_u32()?
        };
        page_dependencies.push(dep);
    }

    if ctx.at_least(5, 6) {
        let asm_count = read_count(r, 48)?;
        r.skip(asm_count * 48)?;
        if ctx.at_least(5, 7) {
            let bone_attach_count = read_count(r, 4)?;
            r.skip(bone_attach_count * 4)?;
            if ctx.at_least(5, 8) {
                let bone_indices_count = read_count(r, 4)?;
                r.skip(bone_indices_count * 4)?;
            }
            let page_range_count = read_count(r, 4)?;
            r.skip(page_range_count * 4)?;
        }
        r.skip(28)?; // MeshBounds (FBoxSphereBounds3f)
    }
    if !ctx.at_least(5, 8) {
        let imposter_count = read_count(r, 2)?;
        r.skip(imposter_count * 2)?;
    }

    let num_root_pages = r.read_i32()?;
    let _position_precision = r.read_i32()?;
    let _normal_precision = if ctx.at_least(5, 2) { r.read_i32()? } else { 9 };
    let _num_input_triangles = r.read_u32()?;
    let _num_input_vertices = r.read_u32()?;
    if !ctx.at_least(5, 6) {
        let _num_input_meshes = r.read_u16()?;
        let _num_input_tex_coords = r.read_u16()?;
    }
    if ctx.at_least(5, 1) {
        let _num_clusters = r.read_u32()?;
    }
    if ctx.at_least(5, 7) {
        let _voxel_materials_mask = r.read_u64()?;
    }
    if ctx.at_least(5, 8) {
        let _num_input_curves = r.read_u32()?;
    }

    if states.is_empty() {
        return Ok(None);
    }
    if num_root_pages < 0 {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("negative Nanite NumRootPages {num_root_pages}"),
        });
    }
    let num_root_pages = num_root_pages as usize;
    let has_streaming_pages = states.len() > num_root_pages;
    let streamable_bytes: &[u8] = match streamable_payload {
        BulkPayload::Bytes(b) => b,
        BulkPayload::MissingExternalFile if has_streaming_pages => {
            return Err(ParseError::Unsupported(
                "Nanite streaming pages of this StaticMesh live in its .ubulk (pass the .ubulk next to the .uasset)".into(),
            ));
        }
        BulkPayload::Empty | BulkPayload::MissingExternalFile => &[],
    };

    // Guard against aliased/overlapping page slices and unbounded dependency fan-out.
    let mut root_ranges = Vec::new();
    let mut stream_ranges = Vec::new();
    let mut total_dep_edges = 0usize;
    for (page_idx, state) in states.iter().enumerate() {
        let start = state.bulk_offset as usize;
        let size = state.bulk_size as usize;
        let end = start
            .checked_add(size)
            .ok_or_else(|| ParseError::InvalidData {
                offset: 0,
                message: format!("Nanite page {page_idx} range overflow"),
            })?;
        if size > 0 {
            if page_idx < num_root_pages {
                root_ranges.push((start, end));
            } else {
                stream_ranges.push((start, end));
            }
        }
        let dep_start = state.dependencies_start as usize;
        let dep_num = (state.dependencies_num as usize)
            .min(page_dependencies.len().saturating_sub(dep_start));
        total_dep_edges = total_dep_edges.saturating_add(dep_num);
        if total_dep_edges > NANITE_MAX_TOTAL_DEP_EDGES {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!(
                    "Nanite total page dependency edges {total_dep_edges} exceeds cap {NANITE_MAX_TOTAL_DEP_EDGES}"
                ),
            });
        }
    }
    for (label, mut ranges) in [("root", root_ranges), ("streamable", stream_ranges)] {
        ranges.sort_unstable();
        for pair in ranges.windows(2) {
            if pair[0].1 > pair[1].0 {
                return Err(ParseError::InvalidData {
                    offset: 0,
                    message: format!(
                        "Nanite {label} pages overlap: {}..{} and {}..{}",
                        pair[0].0, pair[0].1, pair[1].0, pair[1].1
                    ),
                });
            }
        }
    }

    // Pass 1: parse page headers, clusters, triangles, and non-ref vertices.
    let mut pages = Vec::with_capacity(states.len());
    let mut total_clusters = 0usize;
    let mut total_vertices = 0usize;
    for (page_idx, state) in states.iter().enumerate() {
        let source = if page_idx < num_root_pages {
            root_data
        } else {
            streamable_bytes
        };
        let start = state.bulk_offset as usize;
        let size = state.bulk_size as usize;
        let end = start + size;
        let page_bytes = source.get(start..end).ok_or_else(|| {
            if page_idx >= num_root_pages && streamable_bytes.is_empty() {
                ParseError::Unsupported(
                    "Nanite streaming pages of this StaticMesh live in its .ubulk".into(),
                )
            } else {
                ParseError::InvalidData {
                    offset: 0,
                    message: format!(
                        "Nanite page {page_idx} ({start}..{end}) out of bounds ({} bytes)",
                        source.len()
                    ),
                }
            }
        })?;
        let parsed = parse_page_pass1(
            page_bytes,
            state.dependencies_start,
            state.dependencies_num,
            ctx,
        )?;
        total_clusters = total_clusters.saturating_add(parsed.clusters.len());
        if total_clusters > NANITE_MAX_TOTAL_CLUSTERS {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!(
                    "Nanite total cluster count {total_clusters} exceeds cap {NANITE_MAX_TOTAL_CLUSTERS}"
                ),
            });
        }
        let page_verts: usize = parsed.clusters.iter().map(|c| c.vertices.len()).sum();
        total_vertices = total_vertices.saturating_add(page_verts);
        if total_vertices > NANITE_MAX_TOTAL_VERTICES {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!(
                    "Nanite total vertex count {total_vertices} exceeds cap {NANITE_MAX_TOTAL_VERTICES}"
                ),
            });
        }
        pages.push(parsed);
    }

    // Pass 2: resolve vertex references across intra-page and parent pages.
    resolve_all_vertex_references(&mut pages, &page_dependencies, ctx)?;

    // Assemble leaf clusters (EdgeLength < 0.0) into material-grouped sections.
    let mut buckets: BTreeMap<i32, Vec<u32>> = BTreeMap::new();
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();

    for page in &pages {
        for cluster in &page.clusters {
            if cluster.header.b_voxel || cluster.header.edge_length >= 0.0 {
                continue;
            }
            if cluster.triangles.is_empty() || cluster.vertices.is_empty() {
                continue;
            }
            let base_vert = positions.len() as u32;
            for v in &cluster.vertices {
                if !v.pos.iter().all(|c| c.is_finite()) {
                    return Err(ParseError::InvalidData {
                        offset: 0,
                        message: "Nanite decoded non-finite vertex position".into(),
                    });
                }
                positions.push(v.pos);
                let mut n = v.normal;
                let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                if len > 1e-6 && len.is_finite() {
                    n = [n[0] / len, n[1] / len, n[2] / len];
                } else {
                    n = [0.0, 0.0, 1.0];
                }
                normals.push(n);
                let uv0 = v.uvs[0];
                uvs.push([
                    if uv0[0].is_finite() { uv0[0] } else { 0.0 },
                    if uv0[1].is_finite() { uv0[1] } else { 0.0 },
                ]);
            }

            let vcount = cluster.vertices.len() as u32;
            for (tri_idx, tri) in cluster.triangles.iter().enumerate() {
                if tri[0] >= vcount || tri[1] >= vcount || tri[2] >= vcount {
                    return Err(ParseError::InvalidData {
                        offset: 0,
                        message: format!(
                            "Nanite triangle index {:?} out of range (verts={vcount})",
                            tri
                        ),
                    });
                }
                let mat_idx = cluster_material_index(&cluster.material_ranges, tri_idx);
                let bucket = buckets.entry(mat_idx).or_default();
                bucket.push(base_vert + tri[0]);
                bucket.push(base_vert + tri[1]);
                bucket.push(base_vert + tri[2]);
            }
        }
    }

    if positions.is_empty() {
        return Ok(None);
    }

    let mut indices = Vec::new();
    let mut sections = Vec::with_capacity(buckets.len());
    for (material_index, tri_indices) in buckets {
        if tri_indices.is_empty() {
            continue;
        }
        let first_index = indices.len() as u32;
        let index_count = tri_indices.len() as u32;
        indices.extend_from_slice(&tri_indices);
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

fn parse_page_pass1<'a>(
    page_bytes: &'a [u8],
    dependencies_start: u32,
    dependencies_num: u32,
    ctx: &Ctx,
) -> Result<ParsedPage<'a>> {
    let mut r = BinaryReader::new(page_bytes);

    // 1. FFixupChunk
    if ctx.at_least(5, 3) {
        let magic = r.read_u16()?;
        if magic != NANITE_FIXUP_MAGIC {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!("bad Nanite FFixupChunk magic 0x{magic:04X}"),
            });
        }
    }
    let fixup_num_clusters = if ctx.at_least(5, 7) {
        let num_group_fixups = r.read_u16()? as usize;
        let num_part_fixups = r.read_u16()? as usize;
        let num_clusters = r.read_u16()? as usize;
        let num_reconsider_pages = r.read_u16()? as usize;
        let _pad = r.read_u16()?;
        let num_parent_fixups = r.read_u32()? as usize;
        let num_hierarchy_locations = r.read_u32()? as usize;
        let num_cluster_indices = r.read_u32()? as usize;
        let skip_bytes = num_group_fixups
            .saturating_mul(16)
            .saturating_add(num_part_fixups.saturating_mul(12))
            .saturating_add(num_parent_fixups.saturating_mul(10))
            .saturating_add(num_hierarchy_locations.saturating_mul(4))
            .saturating_add(num_reconsider_pages.saturating_mul(2))
            .saturating_add(num_cluster_indices);
        r.skip(skip_bytes)?;
        num_clusters
    } else {
        let num_clusters = r.read_u16()? as usize;
        let num_hierarchy_fixups = r.read_u16()? as usize;
        let num_cluster_fixups = r.read_u16()? as usize;
        if !ctx.at_least(5, 3) {
            r.skip(2)?;
        }
        let skip_bytes = num_hierarchy_fixups
            .saturating_mul(16)
            .saturating_add(num_cluster_fixups.saturating_mul(8));
        r.skip(skip_bytes)?;
        num_clusters
    };

    // 2. FPageDiskHeader
    let page_disk_header_offset = r.position() as usize;
    if !ctx.at_least(5, 4) {
        let _gpu_size = r.read_u32()?;
    }
    let num_clusters = r.read_u32()? as usize;
    if num_clusters != fixup_num_clusters || num_clusters > NANITE_MAX_CLUSTERS_PER_PAGE {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!(
                "Nanite FPageDiskHeader NumClusters {num_clusters} disagrees with fixup {fixup_num_clusters} or exceeds {NANITE_MAX_CLUSTERS_PER_PAGE}"
            ),
        });
    }
    let _num_raw_float4s = r.read_u32()?;
    if !ctx.at_least(5, 4) {
        let _num_tex_coords = r.read_u32()?;
    }
    let page_num_vertex_refs = r.read_u32()?;
    if !ctx.at_least(5, 7) {
        let _decode_info_offset = r.read_u32()?;
    }
    let strip_bitmask_offset = r.read_u32()?;
    let vertex_ref_bitmask_offset = r.read_u32()?;
    let page_disk_header = PageDiskHeader {
        num_vertex_refs: page_num_vertex_refs,
        strip_bitmask_offset,
        vertex_ref_bitmask_offset,
    };

    // 3. FClusterDiskHeader[num_clusters]
    let mut disk_headers = Vec::with_capacity(num_clusters);
    for _ in 0..num_clusters {
        let decode_info_offset = if ctx.at_least(5, 7) { r.read_u32()? } else { 0 };
        let index_data_offset = r.read_u32()?;
        let page_cluster_map_offset = r.read_u32()?;
        let vertex_ref_data_offset = r.read_u32()?;
        let (low_bytes_offset, mid_bytes_offset, high_bytes_offset, pos_off, attr_off) =
            if ctx.at_least(5, 4) {
                (r.read_u32()?, r.read_u32()?, r.read_u32()?, 0, 0)
            } else {
                (0, 0, 0, r.read_u32()?, r.read_u32()?)
            };
        let num_vertex_refs = r.read_u32()?;
        let num_prev_ref_vertices_before_dwords = r.read_u32()?;
        let num_prev_new_vertices_before_dwords = r.read_u32()?;
        disk_headers.push(ClusterDiskHeader {
            decode_info_offset,
            index_data_offset,
            page_cluster_map_offset,
            vertex_ref_data_offset,
            low_bytes_offset,
            mid_bytes_offset,
            high_bytes_offset,
            position_data_offset: pos_off,
            attribute_data_offset: attr_off,
            num_vertex_refs,
            num_prev_ref_vertices_before_dwords,
            num_prev_new_vertices_before_dwords,
        });
    }

    // 4. FPageGPUHeader
    let gpu_page_header_offset = r.position() as usize;
    let gpu_packed = r.read_u32()?;
    let gpu_num_clusters = (gpu_packed & 0xFFFF) as usize;
    r.skip(12)?;
    if gpu_num_clusters != num_clusters {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!(
                "Nanite FPageGPUHeader NumClusters {gpu_num_clusters} != {num_clusters}"
            ),
        });
    }

    // 5. FCluster[num_clusters] in SOA layout
    let cluster_origin = r.position() as usize;
    let stride = 16usize * num_clusters.saturating_sub(1);
    let mut clusters = Vec::with_capacity(num_clusters);
    for (ci, &disk_hdr) in disk_headers.iter().enumerate() {
        r.seek((cluster_origin + 16 * ci) as u64);
        let hdr = read_cluster_soa(&mut r, stride, ctx)?;
        let decoded = decode_cluster_pass1(
            page_bytes,
            page_disk_header_offset,
            gpu_page_header_offset,
            &page_disk_header,
            disk_hdr,
            hdr,
            ci,
            ctx,
        )?;
        clusters.push(decoded);
    }

    Ok(ParsedPage {
        bytes: page_bytes,
        page_disk_header_offset,
        page_disk_header,
        dependencies_start,
        dependencies_num,
        clusters,
    })
}

fn read_cluster_soa(r: &mut BinaryReader, stride: usize, ctx: &Ctx) -> Result<ClusterHeader> {
    // Row 0
    let w0 = r.read_u32()?;
    let (num_verts, _pos_offset) = if ctx.at_least(5, 6) {
        ((w0 & 0x3FFF) as usize, w0 >> 14)
    } else {
        ((w0 & 0x1FF) as usize, w0 >> 9)
    };
    let w1 = r.read_u32()?;
    let num_tris = (w1 & 0xFF) as usize;
    let _index_offset = w1 >> 8;
    let color_min_raw = r.read_u32()?;
    let color_min = color_min_raw.to_le_bytes();
    let w3 = r.read_u32()?;
    let color_bits = [w3 & 0xF, (w3 >> 4) & 0xF, (w3 >> 8) & 0xF, (w3 >> 12) & 0xF];
    if color_bits.iter().any(|&b| b > 8) {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("Nanite cluster color bits out of range: {color_bits:?}"),
        });
    }

    // Row 1
    r.skip(stride)?;
    let pos_start = [r.read_i32()?, r.read_i32()?, r.read_i32()?];
    let p_packed = r.read_u32()?;
    let pos_precision = if ctx.at_least(5, 4) {
        ((p_packed >> 3) & 0x3F) as i32 - 20
    } else {
        ((p_packed >> 4) & 0x1F) as i32 - 8
    };
    let pos_bits = [
        (p_packed >> 9) & 0x1F,
        (p_packed >> 14) & 0x1F,
        (p_packed >> 19) & 0x1F,
    ];
    let normal_precision = if ctx.at_least(5, 2) {
        (p_packed >> 24) & 0xF
    } else {
        9
    };
    let tangent_precision = if ctx.at_least(5, 3) {
        (p_packed >> 28) & 0xF
    } else {
        0
    };
    let pos_scale = 2.0f32.powi(-pos_precision);

    // Row 2 (LODBounds)
    r.skip(stride)?;
    r.skip(16)?;

    // Row 3 (BoxBoundsCenter + LODError + EdgeLength)
    r.skip(stride)?;
    r.skip(12)?;
    let _lod_error = half_to_f32(r.read_u16()?);
    let edge_length = half_to_f32(r.read_u16()?);

    // Row 4 (BoxBoundsExtent + Flags)
    r.skip(stride)?;
    r.skip(16)?;

    // Row 5 (Attributes + DecodeInfo + UVBitOffsets + MaterialEncoding)
    r.skip(stride)?;
    let a0 = r.read_u32()?;
    let _attr_offset = a0 & 0x3F_FFFF;
    let bits_per_attribute = a0 >> 22;
    let a1 = r.read_u32()?;
    let decode_info_offset = a1 & 0x3F_FFFF;
    let (b_has_tangents, num_uvs, color_mode) = if ctx.at_least(5, 5) {
        (
            (a1 >> 22) & 1 != 0,
            ((a1 >> 24) & 0x7) as usize,
            (a1 >> 27) & 0x1,
        )
    } else if ctx.at_least(5, 4) {
        (
            (a1 >> 22) & 1 != 0,
            ((a1 >> 23) & 0x7) as usize,
            (a1 >> 26) & 0x1,
        )
    } else if ctx.at_least(5, 3) {
        (
            (a1 >> 22) & 1 != 0,
            ((a1 >> 23) & 0x7) as usize,
            (a1 >> 26) & 0x3,
        )
    } else {
        (false, ((a1 >> 22) & 0x7) as usize, (a1 >> 25) & 0x3)
    };
    let uv_bit_offsets = r.read_u32()?;
    let material_encoding = r.read_u32()?;

    // Row 6 (UE5.5+: ExtendedData, BrickData, Curve/Parent fields)
    let mut num_curves = 0u32;
    let mut curve_radius_bits = 0u32;
    let mut b_has_curve_radius = false;
    if ctx.at_least(5, 5) {
        r.skip(stride)?;
        r.skip(8)?; // ExtendedData, BrickData
        let curve_word = r.read_u32()?;
        let _parent_word = r.read_u32()?;
        if ctx.at_least(5, 8) {
            num_curves = curve_word & 0xFF;
            curve_radius_bits = (curve_word >> 26) & 0xF;
            b_has_curve_radius = (curve_word >> 30) & 1 != 0;
        }
    }

    // Row 6/7 (UE5.1+: VertReuseBatchInfo)
    if ctx.at_least(5, 1) {
        r.skip(stride)?;
        r.skip(16)?;
    }

    let b_voxel = num_tris == 0 && num_curves == 0;
    if !b_voxel {
        if num_verts > NANITE_MAX_CLUSTER_VERTICES || num_tris > NANITE_MAX_CLUSTER_TRIANGLES {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!(
                    "Nanite cluster counts out of range (verts={num_verts}, tris={num_tris})"
                ),
            });
        }
        if num_uvs > NANITE_MAX_UVS {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!("Nanite cluster NumUVs {num_uvs} > {NANITE_MAX_UVS}"),
            });
        }
        if pos_bits.iter().any(|&b| b > 24) {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!("Nanite cluster PosBits {pos_bits:?} > 24"),
            });
        }
        if normal_precision > 16 {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!("Nanite NormalPrecision {normal_precision} > 16"),
            });
        }
        if tangent_precision > 15 {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!("Nanite TangentPrecision {tangent_precision} > 15"),
            });
        }
    }

    Ok(ClusterHeader {
        num_verts,
        num_tris,
        color_min,
        color_bits,
        pos_start,
        pos_scale,
        pos_bits,
        normal_precision,
        tangent_precision,
        edge_length,
        bits_per_attribute,
        decode_info_offset,
        b_has_tangents,
        b_has_curve_radius,
        curve_radius_bits,
        num_uvs,
        color_mode,
        uv_bit_offsets,
        material_encoding,
        b_voxel,
    })
}

#[allow(clippy::too_many_arguments)]
fn decode_cluster_pass1(
    page: &[u8],
    page_disk_hdr_off: usize,
    gpu_page_hdr_off: usize,
    page_disk_hdr: &PageDiskHeader,
    disk_hdr: ClusterDiskHeader,
    hdr: ClusterHeader,
    cluster_idx: usize,
    ctx: &Ctx,
) -> Result<DecodedCluster> {
    if hdr.b_voxel || hdr.num_verts == 0 || hdr.num_tris == 0 {
        return Ok(DecodedCluster {
            header: hdr,
            disk_header: disk_hdr,
            vertices: Vec::new(),
            triangles: Vec::new(),
            material_ranges: Vec::new(),
            group_ref_to_vertex: Vec::new(),
            group_non_ref_to_vertex: Vec::new(),
        });
    }

    // 1. Material ranges
    let material_ranges = read_material_ranges(page, gpu_page_hdr_off, &hdr)?;

    // 2. Triangles
    let mut triangles = Vec::with_capacity(hdr.num_tris);
    for tri_idx in 0..hdr.num_tris {
        triangles.push(unpack_strip_triangle(
            page,
            page_disk_hdr_off,
            page_disk_hdr,
            &disk_hdr,
            cluster_idx,
            tri_idx,
        )?);
    }

    // 3. VertexRefBitmask -> partition ref & non-ref vertices
    let mask_off = page_disk_hdr_off
        .checked_add(page_disk_hdr.vertex_ref_bitmask_offset as usize)
        .and_then(|o| o.checked_add(cluster_idx * 32))
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: "Nanite VertexRefBitmask offset overflow".into(),
        })?;
    let mask_bytes = page
        .get(mask_off..mask_off + 32)
        .ok_or_else(|| ParseError::InvalidData {
            offset: mask_off as u64,
            message: "Nanite VertexRefBitmask out of bounds".into(),
        })?;
    let mut ref_words = [0u32; 8];
    for (i, w) in ref_words.iter_mut().enumerate() {
        *w = u32::from_le_bytes(mask_bytes[i * 4..i * 4 + 4].try_into().unwrap());
    }

    let mut group_ref_to_vertex = Vec::new();
    let mut group_non_ref_to_vertex = Vec::new();
    for vi in 0..hdr.num_verts {
        let is_ref = (ref_words[vi >> 5] >> (vi & 31)) & 1 != 0;
        if is_ref {
            group_ref_to_vertex.push(vi);
        } else {
            group_non_ref_to_vertex.push(vi);
        }
    }

    if disk_hdr.num_vertex_refs as usize != group_ref_to_vertex.len() {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!(
                "Nanite cluster NumVertexRefs {} != bitmask ref count {}",
                disk_hdr.num_vertex_refs,
                group_ref_to_vertex.len()
            ),
        });
    }

    // 4. UV ranges
    let uv_ranges = read_uv_ranges(
        page,
        page_disk_hdr_off,
        gpu_page_hdr_off,
        &disk_hdr,
        &hdr,
        ctx,
    )?;

    // 5. Decode non-ref vertices
    let mut vertices = vec![NaniteVertex::default(); hdr.num_verts];
    if ctx.at_least(5, 4) {
        decode_non_ref_lmh(
            page,
            page_disk_hdr_off,
            &disk_hdr,
            &hdr,
            &uv_ranges,
            &group_non_ref_to_vertex,
            &mut vertices,
        )?;
    } else {
        decode_non_ref_bitstream(
            page,
            page_disk_hdr_off,
            &disk_hdr,
            &hdr,
            &uv_ranges,
            &group_non_ref_to_vertex,
            &mut vertices,
            ctx,
        )?;
    }

    Ok(DecodedCluster {
        header: hdr,
        disk_header: disk_hdr,
        vertices,
        triangles,
        material_ranges,
        group_ref_to_vertex,
        group_non_ref_to_vertex,
    })
}

fn read_material_ranges(
    page: &[u8],
    gpu_page_hdr_off: usize,
    hdr: &ClusterHeader,
) -> Result<Vec<MaterialRange>> {
    let enc = hdr.material_encoding;
    if enc < 0xFE00_0000 {
        let m0 = (enc & 0x3F) as i32;
        let m1 = ((enc >> 6) & 0x3F) as i32;
        let m2 = ((enc >> 12) & 0x3F) as i32;
        let l0 = (((enc >> 18) & 0x7F) + 1) as usize;
        let l1 = ((enc >> 25) & 0x7F) as usize;
        let mut out = Vec::with_capacity(3);
        out.push(MaterialRange {
            tri_start: 0,
            tri_length: l0,
            material_index: m0,
        });
        if l1 > 0 {
            out.push(MaterialRange {
                tri_start: l0,
                tri_length: l1,
                material_index: m1,
            });
        }
        if l0 + l1 < hdr.num_tris {
            out.push(MaterialRange {
                tri_start: l0 + l1,
                tri_length: hdr.num_tris - (l0 + l1),
                material_index: m2,
            });
        }
        Ok(out)
    } else {
        let table_off_dwords = (enc & 0x7_FFFF) as usize;
        let table_len = (((enc >> 19) & 0x3F) + 1) as usize;
        let byte_off = gpu_page_hdr_off
            .checked_add(table_off_dwords * 4)
            .ok_or_else(|| ParseError::InvalidData {
                offset: 0,
                message: "Nanite MaterialTableOffset overflow".into(),
            })?;
        let byte_end =
            byte_off
                .checked_add(table_len * 4)
                .ok_or_else(|| ParseError::InvalidData {
                    offset: 0,
                    message: "Nanite MaterialTable end overflow".into(),
                })?;
        let slice = page
            .get(byte_off..byte_end)
            .ok_or_else(|| ParseError::InvalidData {
                offset: byte_off as u64,
                message: "Nanite MaterialTable out of bounds".into(),
            })?;
        let mut out = Vec::with_capacity(table_len);
        for i in 0..table_len {
            let val = u32::from_le_bytes(slice[i * 4..i * 4 + 4].try_into().unwrap());
            out.push(MaterialRange {
                tri_start: (val & 0xFF) as usize,
                tri_length: ((val >> 8) & 0xFF) as usize,
                material_index: ((val >> 16) & 0x3F) as i32,
            });
        }
        Ok(out)
    }
}

fn cluster_material_index(ranges: &[MaterialRange], tri_idx: usize) -> i32 {
    for r in ranges {
        if tri_idx >= r.tri_start && tri_idx < r.tri_start + r.tri_length {
            return r.material_index;
        }
    }
    0
}

fn unpack_strip_triangle(
    page: &[u8],
    page_disk_hdr_off: usize,
    page_disk_hdr: &PageDiskHeader,
    disk_hdr: &ClusterDiskHeader,
    cluster_idx: usize,
    tri_idx: usize,
) -> Result<[u32; 3]> {
    let dword_idx = tri_idx >> 5;
    let bit_idx = (tri_idx & 31) as u32;
    let strip_off = page_disk_hdr_off
        .checked_add(page_disk_hdr.strip_bitmask_offset as usize)
        .and_then(|o| o.checked_add((cluster_idx * 4 + dword_idx) * 12))
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: "Nanite StripBitmask offset overflow".into(),
        })?;
    let sb = page
        .get(strip_off..strip_off + 12)
        .ok_or_else(|| ParseError::InvalidData {
            offset: strip_off as u64,
            message: "Nanite StripBitmask out of bounds".into(),
        })?;
    let s_mask = u32::from_le_bytes(sb[0..4].try_into().unwrap());
    let l_mask = u32::from_le_bytes(sb[4..8].try_into().unwrap());
    let w_mask = u32::from_le_bytes(sb[8..12].try_into().unwrap());
    let sl_mask = s_mask & l_mask;
    let head_ref_mask = (sl_mask | !s_mask) & w_mask;
    let prev_bits_mask = (1u32 << bit_idx).wrapping_sub(1);

    let prev_ref_before = if dword_idx == 0 {
        0
    } else {
        (disk_hdr.num_prev_ref_vertices_before_dwords >> (dword_idx * 10 - 10)) & 0x3FF
    } as i32;
    let prev_new_before = if dword_idx == 0 {
        0
    } else {
        (disk_hdr.num_prev_new_vertices_before_dwords >> (dword_idx * 10 - 10)) & 0x3FF
    } as i32;

    let cur_ref = (((sl_mask & prev_bits_mask).count_ones() << 1)
        + (w_mask & prev_bits_mask).count_ones()) as i32;
    let cur_new = (((s_mask & prev_bits_mask).count_ones() << 1) + bit_idx) as i32 - cur_ref;
    let num_prev_ref = prev_ref_before + cur_ref;
    let num_prev_new = prev_new_before + cur_new;

    let is_start = (((s_mask >> bit_idx) & 1) as i32).wrapping_neg(); // -1 or 0
    let is_left = (((l_mask >> bit_idx) & 1) as i32).wrapping_neg();
    let is_ref = (((w_mask >> bit_idx) & 1) as i32).wrapping_neg();

    let base_vertex = num_prev_new.wrapping_sub(1);
    let idx_base = page_disk_hdr_off
        .checked_add(disk_hdr.index_data_offset as usize)
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: "Nanite IndexData offset overflow".into(),
        })?;
    let bit_pos = (num_prev_ref + !is_start) * 5;
    let mut index_data = read_unaligned_u32(page, idx_base, bit_pos)?;

    let (x, mut y, mut z): (i32, i32, i32);
    if is_start != 0 {
        let minus_num_ref = (is_left << 1) + is_ref;
        let mut next_vertex = num_prev_new;
        if minus_num_ref <= -1 {
            x = base_vertex.wrapping_sub((index_data & 31) as i32);
            index_data >>= 5;
        } else {
            x = next_vertex;
            next_vertex += 1;
        }
        if minus_num_ref <= -2 {
            y = base_vertex.wrapping_sub((index_data & 31) as i32);
            index_data >>= 5;
        } else {
            y = next_vertex;
            next_vertex += 1;
        }
        if minus_num_ref <= -3 {
            z = base_vertex.wrapping_sub((index_data & 31) as i32);
        } else {
            z = next_vertex;
        }
    } else {
        if bit_idx == 0 {
            return Err(ParseError::InvalidData {
                offset: strip_off as u64,
                message: "Nanite non-start triangle at bit index 0".into(),
            });
        }
        let prev_bit = bit_idx - 1;
        let is_prev_start = (((s_mask >> prev_bit) & 1) as i32).wrapping_neg();
        let is_prev_head_ref = (((head_ref_mask >> prev_bit) & 1) as i32).wrapping_neg();
        let num_prev_new_in_tri = is_prev_start
            & (3 - ((((l_mask >> prev_bit) & 1) << 1) | ((w_mask >> prev_bit) & 1)) as i32);

        y = base_vertex.wrapping_add(
            is_prev_head_ref & (num_prev_new_in_tri.wrapping_sub((index_data & 31) as i32)),
        );
        z = num_prev_new.wrapping_add(is_ref & (-1i32 - ((index_data >> 5) & 31) as i32));

        let search_mask = s_mask | (l_mask ^ (is_left as u32));
        let masked = search_mask & prev_bits_mask;
        if masked == 0 {
            return Err(ParseError::InvalidData {
                offset: strip_off as u64,
                message: "Nanite strip search mask found no predecessor".into(),
            });
        }
        let found_bit = 31 - masked.leading_zeros();
        let is_found_case_s = (((s_mask >> found_bit) & 1) as i32).wrapping_neg();
        let found_prev_mask = (1u32 << found_bit).wrapping_sub(1);
        let found_cur_ref = (((sl_mask & found_prev_mask).count_ones() << 1)
            + (w_mask & found_prev_mask).count_ones()) as i32;
        let found_cur_new =
            (((s_mask & found_prev_mask).count_ones() << 1) + found_bit) as i32 - found_cur_ref;
        let found_num_prev_new = prev_new_before + found_cur_new;
        let found_num_prev_ref = prev_ref_before + found_cur_ref;

        let found_num_ref =
            ((((l_mask >> found_bit) & 1) << 1) + ((w_mask >> found_bit) & 1)) as i32;
        let is_before_found_ref = if found_bit > 0 {
            ((head_ref_mask >> (found_bit - 1)) & 1) != 0
        } else {
            false
        };
        let read_offset = if is_found_case_s != 0 { is_left } else { 1 };
        let found_idx_data =
            read_unaligned_u32(page, idx_base, (found_num_prev_ref - read_offset) * 5)?;
        let found_index = (found_num_prev_new - 1) - ((found_idx_data & 31) as i32);

        let cond = if is_found_case_s != 0 {
            found_num_ref >= 1 - is_left
        } else {
            is_before_found_ref
        };
        let found_new_vert = found_num_prev_new
            + if is_found_case_s != 0 {
                is_left & i32::from(found_num_ref == 0)
            } else {
                -1
            };
        x = if cond { found_index } else { found_new_vert };

        if is_left != 0 {
            std::mem::swap(&mut y, &mut z);
        }
    }

    if x < 0 || y < 0 || z < 0 {
        return Err(ParseError::InvalidData {
            offset: idx_base as u64,
            message: format!("Nanite decoded negative strip index ({x}, {y}, {z})"),
        });
    }
    let mut tri = [x as u32, y as u32, z as u32];
    if tri[1] < tri[0].min(tri[2]) {
        tri = [tri[1], tri[2], tri[0]];
    } else if tri[2] < tri[0].min(tri[1]) {
        tri = [tri[2], tri[0], tri[1]];
    }
    Ok(tri)
}

fn read_unaligned_u32(buf: &[u8], base: usize, bit_offset: i32) -> Result<u32> {
    if bit_offset < -32 {
        return Err(ParseError::InvalidData {
            offset: base as u64,
            message: format!("negative bit offset {bit_offset}"),
        });
    }
    if bit_offset < 0 {
        let neg_bits = (-bit_offset) as usize;
        let byte_delta = bit_offset.div_euclid(8) as isize;
        let bit_shift = bit_offset.rem_euclid(8) as usize;
        if let Some(byte_off) = base.checked_add_signed(byte_delta) {
            if byte_off >= buf.len() {
                return Err(ParseError::InvalidData {
                    offset: byte_off as u64,
                    message: "Nanite unaligned read past end of page".into(),
                });
            }
            let mut raw = [0u8; 8];
            let avail = (buf.len() - byte_off).min(8);
            raw[..avail].copy_from_slice(&buf[byte_off..byte_off + avail]);
            let val = u64::from_le_bytes(raw);
            return Ok(((val >> bit_shift) & 0xFFFF_FFFF) as u32);
        }
        if base >= buf.len() {
            return Err(ParseError::InvalidData {
                offset: base as u64,
                message: "Nanite unaligned read past end of page".into(),
            });
        }
        let mut raw = [0u8; 8];
        let avail = (buf.len() - base).min(8);
        raw[..avail].copy_from_slice(&buf[base..base + avail]);
        let val = u64::from_le_bytes(raw) << neg_bits;
        return Ok((val & 0xFFFF_FFFF) as u32);
    }
    let byte_off = base + (bit_offset as usize >> 3);
    let bit_shift = (bit_offset as usize) & 7;
    if byte_off >= buf.len() {
        return Err(ParseError::InvalidData {
            offset: byte_off as u64,
            message: "Nanite unaligned read past end of page".into(),
        });
    }
    let mut raw = [0u8; 8];
    let avail = (buf.len() - byte_off).min(8);
    raw[..avail].copy_from_slice(&buf[byte_off..byte_off + avail]);
    let val = u64::from_le_bytes(raw);
    Ok(((val >> bit_shift) & 0xFFFF_FFFF) as u32)
}

fn read_uv_ranges(
    page: &[u8],
    page_disk_hdr_off: usize,
    gpu_page_hdr_off: usize,
    disk_hdr: &ClusterDiskHeader,
    hdr: &ClusterHeader,
    ctx: &Ctx,
) -> Result<Vec<UvRange>> {
    if hdr.num_uvs == 0 {
        return Ok(Vec::new());
    }
    let base = if ctx.at_least(5, 7) && disk_hdr.decode_info_offset != 0 {
        page_disk_hdr_off.checked_add(disk_hdr.decode_info_offset as usize)
    } else {
        gpu_page_hdr_off.checked_add(hdr.decode_info_offset as usize)
    }
    .ok_or_else(|| ParseError::InvalidData {
        offset: 0,
        message: "Nanite DecodeInfoOffset overflow".into(),
    })?;

    let mut out = Vec::with_capacity(hdr.num_uvs);
    if ctx.at_least(5, 4) {
        let len = hdr.num_uvs * 8;
        let bytes = page
            .get(base..base + len)
            .ok_or_else(|| ParseError::InvalidData {
                offset: base as u64,
                message: "Nanite FUVRange table out of bounds".into(),
            })?;
        for i in 0..hdr.num_uvs {
            let p0 = u32::from_le_bytes(bytes[i * 8..i * 8 + 4].try_into().unwrap());
            let p1 = u32::from_le_bytes(bytes[i * 8 + 4..i * 8 + 8].try_into().unwrap());
            let min = [p0 >> 5, p1 >> 5];
            let num_bits = [p0 & 0x1F, p1 & 0x1F];
            if num_bits[0] > 24 || num_bits[1] > 24 {
                return Err(ParseError::InvalidData {
                    offset: base as u64,
                    message: format!("Nanite FUVRange NumBits {num_bits:?} out of range"),
                });
            }
            let bytes_per_value = num_bits[0].max(num_bits[1]).div_ceil(8) as usize;
            out.push(UvRange::New {
                min,
                num_bits,
                bytes_per_value,
            });
        }
    } else {
        let len = hdr.num_uvs * 32;
        let bytes = page
            .get(base..base + len)
            .ok_or_else(|| ParseError::InvalidData {
                offset: base as u64,
                message: "Nanite FUVRange_Old table out of bounds".into(),
            })?;
        for i in 0..hdr.num_uvs {
            let s = &bytes[i * 32..(i + 1) * 32];
            let r32 = |o: usize| i32::from_le_bytes(s[o..o + 4].try_into().unwrap());
            let u32_at = |o: usize| u32::from_le_bytes(s[o..o + 4].try_into().unwrap());
            out.push(UvRange::Old {
                min: [r32(0), r32(4)],
                gap_start: [u32_at(8), u32_at(12)],
                gap_length: [u32_at(16), u32_at(20)],
                precision: r32(24),
            });
        }
    }
    Ok(out)
}

fn decode_zigzag(u: u32) -> i32 {
    ((u >> 1) as i32) ^ -((u & 1) as i32)
}

struct LmhReader<'a> {
    page: &'a [u8],
    offsets: [usize; 3],
}

impl<'a> LmhReader<'a> {
    fn read_and_advance(
        &mut self,
        components: usize,
        count: usize,
        num_elems: usize,
        prev: &mut [i32],
    ) -> Result<Vec<Vec<i32>>> {
        if components > self.offsets.len() {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!(
                    "Nanite LMH byte plane count {components} exceeds {}",
                    self.offsets.len()
                ),
            });
        }
        let mut results = Vec::with_capacity(num_elems);
        for elem_idx in 0..num_elems {
            let mut row = Vec::with_capacity(count);
            for (comp_idx, prev_val) in prev.iter_mut().enumerate().take(count) {
                let mut packed: u32 = 0;
                for plane in 0..components {
                    let off = self.offsets[plane] + elem_idx * count + comp_idx;
                    let byte = *self.page.get(off).ok_or_else(|| ParseError::InvalidData {
                        offset: off as u64,
                        message: "Nanite LMH stream out of bounds".into(),
                    })?;
                    packed |= (byte as u32) << (plane * 8);
                }
                let val = prev_val.wrapping_add(decode_zigzag(packed));
                *prev_val = val;
                row.push(val);
            }
            results.push(row);
        }
        let step = count * num_elems;
        for offset in self.offsets.iter_mut().take(components) {
            *offset += step;
        }
        Ok(results)
    }
}

fn decode_non_ref_lmh(
    page: &[u8],
    page_disk_hdr_off: usize,
    disk_hdr: &ClusterDiskHeader,
    hdr: &ClusterHeader,
    uv_ranges: &[UvRange],
    non_ref_to_vert: &[usize],
    vertices: &mut [NaniteVertex],
) -> Result<()> {
    let n = non_ref_to_vert.len();
    if n == 0 {
        return Ok(());
    }
    let mut lmh = LmhReader {
        page,
        offsets: [
            page_disk_hdr_off + disk_hdr.low_bytes_offset as usize,
            page_disk_hdr_off + disk_hdr.mid_bytes_offset as usize,
            page_disk_hdr_off + disk_hdr.high_bytes_offset as usize,
        ],
    };

    // 1. Positions
    let pos_bytes = hdr.pos_bits[0]
        .max(hdr.pos_bits[1])
        .max(hdr.pos_bits[2])
        .div_ceil(8) as usize;
    let mut prev_pos = [
        ((1u32 << hdr.pos_bits[0]) >> 1) as i32,
        ((1u32 << hdr.pos_bits[1]) >> 1) as i32,
        ((1u32 << hdr.pos_bits[2]) >> 1) as i32,
    ];
    let pos_rows = lmh.read_and_advance(pos_bytes, 3, n, &mut prev_pos)?;
    let pos_masks = hdr
        .pos_bits
        .map(|b| (1u32.checked_shl(b).unwrap_or(0)).wrapping_sub(1) as i32);

    // 2. Normals
    let norm_bytes = hdr.normal_precision.div_ceil(8) as usize;
    let mut prev_norm = [0i32; 2];
    let norm_rows = lmh.read_and_advance(norm_bytes, 2, n, &mut prev_norm)?;
    let norm_mask = (1u32.checked_shl(hdr.normal_precision).unwrap_or(0)).wrapping_sub(1) as i32;

    // 3. Optional tangents
    if hdr.b_has_tangents {
        let tan_bytes = (hdr.tangent_precision + 1).div_ceil(8) as usize;
        let mut prev_tan = [0i32; 1];
        let _ = lmh.read_and_advance(tan_bytes, 1, n, &mut prev_tan)?;
    }

    // 4. Optional curve radius
    if hdr.b_has_curve_radius {
        let cr_bytes = hdr.curve_radius_bits.div_ceil(8) as usize;
        let mut prev_cr = [0i32; 1];
        let _ = lmh.read_and_advance(cr_bytes, 1, n, &mut prev_cr)?;
    }

    // 5. Optional vertex color
    if hdr.color_mode == NANITE_VERTEX_COLOR_MODE_VARIABLE {
        let mut prev_col = [0i32; 4];
        let _ = lmh.read_and_advance(1, 4, n, &mut prev_col)?;
    }

    // 6. UVs
    let mut uv_rows_per_ch = Vec::with_capacity(hdr.num_uvs);
    for uv_range in uv_ranges {
        if let UvRange::New {
            bytes_per_value, ..
        } = *uv_range
        {
            let mut prev_uv = [0i32; 2];
            uv_rows_per_ch.push(lmh.read_and_advance(bytes_per_value, 2, n, &mut prev_uv)?);
        }
    }

    for (local_i, &vert_idx) in non_ref_to_vert.iter().enumerate() {
        let pr = &pos_rows[local_i];
        let raw_pos = [
            (pr[0] & pos_masks[0]).wrapping_add(hdr.pos_start[0]),
            (pr[1] & pos_masks[1]).wrapping_add(hdr.pos_start[1]),
            (pr[2] & pos_masks[2]).wrapping_add(hdr.pos_start[2]),
        ];
        let pos = [
            raw_pos[0] as f32 * hdr.pos_scale,
            raw_pos[1] as f32 * hdr.pos_scale,
            raw_pos[2] as f32 * hdr.pos_scale,
        ];
        let nr = &norm_rows[local_i];
        let nx = (nr[0] & norm_mask) as u32;
        let ny = (nr[1] & norm_mask) as u32;
        let packed_norm = (ny << hdr.normal_precision) | nx;
        let normal = unpack_normals(packed_norm, hdr.normal_precision);

        let mut uvs = [[0.0f32; 2]; NANITE_MAX_UVS];
        for (ch, uv_range) in uv_ranges.iter().enumerate() {
            if let UvRange::New { min, num_bits, .. } = *uv_range {
                let row = &uv_rows_per_ch[ch][local_i];
                let m0 = (1u32.checked_shl(num_bits[0]).unwrap_or(0)).wrapping_sub(1);
                let m1 = (1u32.checked_shl(num_bits[1]).unwrap_or(0)).wrapping_sub(1);
                let u_enc = ((row[0] as u32) & m0).wrapping_add(min[0]);
                let v_enc = ((row[1] as u32) & m1).wrapping_add(min[1]);
                uvs[ch] = [decode_uv_float(u_enc, 14), decode_uv_float(v_enc, 14)];
            }
        }

        vertices[vert_idx] = NaniteVertex {
            raw_pos,
            pos,
            normal,
            uvs,
        };
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn decode_non_ref_bitstream(
    page: &[u8],
    page_disk_hdr_off: usize,
    disk_hdr: &ClusterDiskHeader,
    hdr: &ClusterHeader,
    uv_ranges: &[UvRange],
    non_ref_to_vert: &[usize],
    vertices: &mut [NaniteVertex],
    ctx: &Ctx,
) -> Result<()> {
    let n = non_ref_to_vert.len();
    if n == 0 {
        return Ok(());
    }
    let pos_bits_total = (hdr.pos_bits[0] + hdr.pos_bits[1] + hdr.pos_bits[2]) as usize;
    let src_pos_stride_bits = (pos_bits_total + 7) & !7;
    let src_attr_stride_bits = (hdr.bits_per_attribute as usize + 7) & !7;
    let pos_base = page_disk_hdr_off + disk_hdr.position_data_offset as usize;
    let attr_base = page_disk_hdr_off + disk_hdr.attribute_data_offset as usize;

    for (local_i, &vert_idx) in non_ref_to_vert.iter().enumerate() {
        let mut pos_reader = BitStreamReader::new(page, pos_base, local_i * src_pos_stride_bits);
        let px = pos_reader.read(hdr.pos_bits[0] as usize)? as i32;
        let py = pos_reader.read(hdr.pos_bits[1] as usize)? as i32;
        let pz = pos_reader.read(hdr.pos_bits[2] as usize)? as i32;
        let raw_pos = [
            px.wrapping_add(hdr.pos_start[0]),
            py.wrapping_add(hdr.pos_start[1]),
            pz.wrapping_add(hdr.pos_start[2]),
        ];
        let pos = [
            raw_pos[0] as f32 * hdr.pos_scale,
            raw_pos[1] as f32 * hdr.pos_scale,
            raw_pos[2] as f32 * hdr.pos_scale,
        ];

        let mut attr_reader = BitStreamReader::new(page, attr_base, local_i * src_attr_stride_bits);
        let packed_norm = attr_reader.read((2 * hdr.normal_precision) as usize)?;
        let normal = unpack_normals(packed_norm, hdr.normal_precision);

        if ctx.at_least(5, 3) && hdr.b_has_tangents {
            let _ = attr_reader.read((hdr.tangent_precision + 1) as usize)?;
        }

        if hdr.color_mode == NANITE_VERTEX_COLOR_MODE_VARIABLE {
            let total_color_bits: usize = hdr.color_bits.iter().map(|&b| b as usize).sum();
            let _ = attr_reader.read(total_color_bits)?;
        } else {
            let _ = hdr.color_min;
        }

        let mut uvs = [[0.0f32; 2]; NANITE_MAX_UVS];
        for (ch, uv_range) in uv_ranges.iter().enumerate() {
            if let UvRange::Old {
                min,
                gap_start,
                gap_length,
                precision,
            } = *uv_range
            {
                let ux_bits = ((hdr.uv_bit_offsets >> (ch * 8)) & 0xF) as usize;
                let uy_bits = ((hdr.uv_bit_offsets >> (ch * 8 + 4)) & 0xF) as usize;
                let raw_u = attr_reader.read(ux_bits)?;
                let raw_v = attr_reader.read(uy_bits)?;
                let scale = 2.0f32.powi(precision.saturating_neg());
                let u_adj = if raw_u > gap_start[0] {
                    raw_u.wrapping_add(gap_length[0])
                } else {
                    raw_u
                };
                let v_adj = if raw_v > gap_start[1] {
                    raw_v.wrapping_add(gap_length[1])
                } else {
                    raw_v
                };
                uvs[ch] = [
                    (u_adj as i32).wrapping_add(min[0]) as f32 * scale,
                    (v_adj as i32).wrapping_add(min[1]) as f32 * scale,
                ];
            }
        }

        vertices[vert_idx] = NaniteVertex {
            raw_pos,
            pos,
            normal,
            uvs,
        };
    }

    Ok(())
}

struct BitStreamReader<'a> {
    data: &'a [u8],
    base_byte: usize,
    bit_offset: usize,
}

impl<'a> BitStreamReader<'a> {
    fn new(data: &'a [u8], base_byte: usize, bit_offset: usize) -> Self {
        Self {
            data,
            base_byte,
            bit_offset,
        }
    }

    fn read(&mut self, num_bits: usize) -> Result<u32> {
        if num_bits == 0 {
            return Ok(0);
        }
        if num_bits > 32 {
            return Err(ParseError::InvalidData {
                offset: self.base_byte as u64,
                message: format!("Nanite BitStreamReader num_bits {num_bits} > 32"),
            });
        }
        let byte_off = self.base_byte + (self.bit_offset >> 3);
        let shift = self.bit_offset & 7;
        if byte_off >= self.data.len() && shift + num_bits > 0 {
            return Err(ParseError::InvalidData {
                offset: byte_off as u64,
                message: "Nanite BitStreamReader past end of page".into(),
            });
        }
        let mut raw = [0u8; 8];
        let avail = (self.data.len() - byte_off).min(8);
        raw[..avail].copy_from_slice(&self.data[byte_off..byte_off + avail]);
        let needed_bytes = (shift + num_bits).div_ceil(8);
        if avail < needed_bytes {
            return Err(ParseError::InvalidData {
                offset: byte_off as u64,
                message: "Nanite BitStreamReader truncated".into(),
            });
        }
        let val = u64::from_le_bytes(raw);
        let mask = if num_bits == 32 {
            u64::from(u32::MAX)
        } else {
            (1u64 << num_bits) - 1
        };
        self.bit_offset += num_bits;
        Ok(((val >> shift) & mask) as u32)
    }
}

fn unpack_normals(packed: u32, precision: u32) -> [f32; 3] {
    if precision == 0 {
        return [0.0, 0.0, 1.0];
    }
    let mask = (1u32 << precision) - 1;
    let f0 = (packed & mask) as f32 * (2.0 / mask as f32) - 1.0;
    let f1 = ((packed >> precision) & mask) as f32 * (2.0 / mask as f32) - 1.0;
    let z = 1.0 - f0.abs() - f1.abs();
    let t = (-z).clamp(0.0, 1.0);
    let x = if f0 >= 0.0 { f0 - t } else { f0 + t };
    let y = if f1 >= 0.0 { f1 - t } else { f1 + t };
    let len = (x * x + y * y + z * z).sqrt();
    if len > 1e-6 && len.is_finite() {
        [x / len, y / len, z / len]
    } else {
        [0.0, 0.0, 1.0]
    }
}

fn decode_uv_float(encoded: u32, num_mantissa_bits: u32) -> f32 {
    let num_exp_bits = 5u32;
    let mask = (1u32 << (num_exp_bits + num_mantissa_bits)) - 1;
    let b_neg = encoded <= mask;
    let em = (if b_neg { !encoded } else { encoded }) & mask;
    let mut res = f32::from_bits(0x3F00_0000u32 + (em << (23 - num_mantissa_bits)));
    res = res.min(res * 2.0 - 1.0);
    if b_neg {
        -res
    } else {
        res
    }
}

fn page_resolution_order(pages: &[ParsedPage<'_>], page_dependencies: &[u32]) -> Vec<usize> {
    let n = pages.len();
    let mut dependents = vec![Vec::<usize>::new(); n];
    let mut in_degree = vec![0usize; n];

    for (page_idx, page) in pages.iter().enumerate() {
        let start = page.dependencies_start as usize;
        let end = start
            .saturating_add(page.dependencies_num as usize)
            .min(page_dependencies.len());
        if start >= end {
            continue;
        }
        let mut seen_deps = HashSet::<usize>::new();
        for &dep_raw in &page_dependencies[start..end] {
            let dep = dep_raw as usize;
            // Self-dependency & out-of-range guard.
            if dep >= n || dep == page_idx || !seen_deps.insert(dep) {
                continue;
            }
            dependents[dep].push(page_idx);
            in_degree[page_idx] += 1;
        }
    }

    let mut queue = VecDeque::new();
    for (idx, &deg) in in_degree.iter().enumerate() {
        if deg == 0 {
            queue.push_back(idx);
        }
    }

    let mut order = Vec::with_capacity(n);
    let mut placed = vec![false; n];
    while let Some(u) = queue.pop_front() {
        order.push(u);
        placed[u] = true;
        for &v in &dependents[u] {
            in_degree[v] -= 1;
            if in_degree[v] == 0 {
                queue.push_back(v);
            }
        }
    }

    // Cycle guard: append any cyclic pages deterministically so resolution always terminates.
    if order.len() < n {
        for (idx, &is_placed) in placed.iter().enumerate() {
            if !is_placed {
                order.push(idx);
            }
        }
    }
    order
}

fn parent_page(deps: &[u32], start: u32, count: u32, parent: usize) -> Result<usize> {
    deps.get(start as usize..)
        .and_then(|pages| pages.get(..count as usize))
        .and_then(|pages| pages.get(parent.checked_sub(1)?))
        .map(|&page| page as usize)
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: format!("Nanite parent {parent} outside page dependencies"),
        })
}

fn resolve_all_vertex_references(
    pages: &mut [ParsedPage<'_>],
    page_dependencies: &[u32],
    ctx: &Ctx,
) -> Result<()> {
    let is_54 = ctx.at_least(5, 4);
    let order = page_resolution_order(pages, page_dependencies);
    for page_idx in order {
        let num_clusters = pages[page_idx].clusters.len();
        for cluster_idx in 0..num_clusters {
            let num_refs = pages[page_idx].clusters[cluster_idx]
                .group_ref_to_vertex
                .len();
            if num_refs == 0 {
                continue;
            }
            let page_bytes = pages[page_idx].bytes;
            let pdh_off = pages[page_idx].page_disk_header_offset;
            let page_num_vertex_refs = pages[page_idx].page_disk_header.num_vertex_refs as usize;
            let disk_hdr = pages[page_idx].clusters[cluster_idx].disk_header;
            let pos_scale = pages[page_idx].clusters[cluster_idx].header.pos_scale;

            let mut resolved = Vec::with_capacity(num_refs);
            let mut prev_ref_vertex_index = 0i32;

            for r_idx in 0..num_refs {
                let pci_off = pdh_off + disk_hdr.vertex_ref_data_offset as usize + r_idx;
                let page_cluster_index =
                    *page_bytes
                        .get(pci_off)
                        .ok_or_else(|| ParseError::InvalidData {
                            offset: pci_off as u64,
                            message: "Nanite VertexRefData PageClusterIndex out of bounds".into(),
                        })? as usize;

                let pcm_off =
                    pdh_off + disk_hdr.page_cluster_map_offset as usize + page_cluster_index * 4;
                let pcm_bytes = page_bytes.get(pcm_off..pcm_off + 4).ok_or_else(|| {
                    ParseError::InvalidData {
                        offset: pcm_off as u64,
                        message: "Nanite PageClusterMap out of bounds".into(),
                    }
                })?;
                let page_cluster_data = u32::from_le_bytes(pcm_bytes.try_into().unwrap());
                let parent_page_index = (page_cluster_data >> 8) as usize;
                let src_local_cluster_idx = (page_cluster_data & 0xFF) as usize;

                let scv_off = pdh_off
                    + disk_hdr.vertex_ref_data_offset as usize
                    + r_idx
                    + page_num_vertex_refs;
                let scv_raw = *page_bytes
                    .get(scv_off)
                    .ok_or_else(|| ParseError::InvalidData {
                        offset: scv_off as u64,
                        message: "Nanite VertexRefData SrcCodedVertexIndex out of bounds".into(),
                    })?;
                let src_coded_vert = if is_54 {
                    let next = prev_ref_vertex_index.wrapping_add(decode_zigzag(scv_raw as u32));
                    prev_ref_vertex_index = next;
                    (next & 0xFF) as usize
                } else {
                    scv_raw as usize
                };

                let src_page_idx = if parent_page_index != 0 {
                    parent_page(
                        page_dependencies,
                        pages[page_idx].dependencies_start,
                        pages[page_idx].dependencies_num,
                        parent_page_index,
                    )?
                } else {
                    page_idx
                };

                let src_cluster = pages
                    .get(src_page_idx)
                    .and_then(|p| p.clusters.get(src_local_cluster_idx))
                    .ok_or_else(|| ParseError::InvalidData {
                        offset: 0,
                        message: format!(
                            "Nanite ref target page={src_page_idx} cluster={src_local_cluster_idx} out of bounds"
                        ),
                    })?;

                let real_src_vert = if is_54 || parent_page_index != 0 {
                    src_coded_vert
                } else {
                    *src_cluster
                        .group_non_ref_to_vertex
                        .get(src_coded_vert)
                        .ok_or_else(|| ParseError::InvalidData {
                            offset: 0,
                            message: format!(
                                "Nanite GroupNonRefToVertex[{src_coded_vert}] out of bounds"
                            ),
                        })?
                };

                let mut v = src_cluster
                    .vertices
                    .get(real_src_vert)
                    .cloned()
                    .ok_or_else(|| ParseError::InvalidData {
                        offset: 0,
                        message: format!("Nanite ref source vertex {real_src_vert} out of bounds"),
                    })?;
                v.pos = [
                    v.raw_pos[0] as f32 * pos_scale,
                    v.raw_pos[1] as f32 * pos_scale,
                    v.raw_pos[2] as f32 * pos_scale,
                ];
                let dst_vert = pages[page_idx].clusters[cluster_idx].group_ref_to_vertex[r_idx];
                resolved.push((dst_vert, v));
            }

            let dst_cluster = &mut pages[page_idx].clusters[cluster_idx];
            for (dst_vert, v) in resolved {
                dst_cluster.vertices[dst_vert] = v;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_cannot_use_next_pages_dependencies() {
        assert_eq!(parent_page(&[2, 1], 0, 1, 1).unwrap(), 2);
        assert!(matches!(
            parent_page(&[2, 1], 0, 1, 2),
            Err(ParseError::InvalidData { .. })
        ));
    }

    #[test]
    fn decode_uv_float_round_trips_zero_and_unit_values() {
        let u0 = decode_uv_float(1u32 << 19, 14);
        assert!((u0 - 0.0).abs() < 1e-6, "expected 0.0, got {u0}");
        let u_one = decode_uv_float((1u32 << 19) + (1u32 << 14), 14);
        assert!((u_one - 1.0).abs() < 1e-6, "expected 1.0, got {u_one}");
        let u_neg = decode_uv_float(((1u32 << 19) - 1) - (1u32 << 14), 14);
        assert!((u_neg + 1.0).abs() < 1e-6, "expected -1.0, got {u_neg}");
    }

    #[test]
    fn unpack_normals_produces_unit_length_vectors() {
        for prec in [9u32, 12, 15] {
            let mask = (1u32 << prec) - 1;
            for (a, b) in [(0, 0), (mask / 2, mask / 2), (mask, mask / 4)] {
                let packed = (b << prec) | a;
                let n = unpack_normals(packed, prec);
                let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                assert!((len - 1.0).abs() < 1e-4, "len={len} for prec={prec}");
            }
        }
    }
}
