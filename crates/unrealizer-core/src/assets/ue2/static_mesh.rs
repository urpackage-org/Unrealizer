// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE2 `UStaticMesh` deserialization (UEViewer `UnMesh2.h` /
//! `UnMesh2.cpp` `UStaticMesh::Serialize` / `ConvertMesh`).
//!
//! A UE2 StaticMesh stores render geometry as parallel streams: a float
//! position+normal vertex stream, a color/alpha stream each, one UV stream per
//! set, and two uint16 index buffers. Sections describe index runs (first
//! index + face count); materials are assigned to sections by order (section
//! *i* uses material *i*, per `ConvertMesh`).
//!
//! The collision tree (kDOP / `FStaticMeshCollision*`) is intentionally
//! dropped — UEViewer skips it the same way (`goto skip_remaining`), and the
//! per-game layouts differ. This reader supports the standard UE2 (UT2003 /
//! UT2004 / UE2Runtime) layout at package version >= 112 and UC2 Xbox packed
//! streams, including the external arrays and push buffers in XPR1 bundles.
//!
//! Output is a static `IrSkeletalMesh` (no skeleton, no influences). The glTF
//! and FBX exporters treat influence-less meshes as static, so this reader
//! plugs straight into both without any skin data.

use super::xpr::{find_mesh_bundle, Bundle};
use crate::assets::common::{ensure_count, export_reader, FBox, PkgReader};
use crate::error::{ParseError, Result};
use crate::ir::{IrMeshMaterial, IrMeshSection, IrSkeletalMesh, IrVertex};
use crate::package::{ExportEntry, Package};

/// `FStaticMeshSection`: position + index-run metadata for one material slot.
struct RawSection {
    is_strip: bool,
    first_index: u32,
    num_faces: u32,
}

/// A parsed vertex: float position + normal (UVs come from the UV stream).
struct RawVertex {
    position: [f32; 3],
    normal: [f32; 3],
}

/// Parse a UE2 `UStaticMesh` export into a static IR mesh (no skeleton, no
/// skinning influences). To the exporters this reads as a static mesh: FBX
/// emits a plain `Mesh` model with no `Skin` deformer, and glTF the same.
pub(super) fn parse_static_mesh(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Result<IrSkeletalMesh> {
    let mut r = export_reader(pkg, export, data)?;
    read_static_mesh(pkg, export, &mut r)
}

fn read_static_mesh(
    pkg: &Package,
    export: &ExportEntry,
    r: &mut PkgReader<'_>,
) -> Result<IrSkeletalMesh> {
    // UObject::Serialize: script-property tag list. Materials are a serialized
    // property here (`Materials`, an array of FStaticMeshMaterial).
    // UPrimitive::Serialize: bounds.
    let props =
        crate::assets::common::read_property_list_ue12_struct_arrays(r, pkg, &["Materials"])?;
    let section_materials = materials_from_props(pkg, &props);
    let bounds = crate::assets::common::read_fbox(r)?;
    let _sphere = crate::assets::common::read_fsphere(r)?;

    // Pre-retail Unreal II builds (`v110`, licensee `1585`, e.g.
    // `ParticleRes/ImpactFX.u`) use the pre-v112 inline StaticMesh layout: no
    // second `FBox`, inline section material ref, and interleaved 32-byte
    // vertices (position, normal, UV).
    if pkg.header.is_unreal2() && pkg.header.licensee_version == 1585 {
        return parse_static_mesh_u2_early(export, r, bounds, &section_materials);
    }

    // Unreal II (version 110) already writes the version-112 layout.
    if r.version < 112 && !pkg.header.is_unreal2() {
        return Err(ParseError::Unsupported(format!(
            "UE2 StaticMesh for package version {} (< 112) is not supported yet",
            r.version
        )));
    }

    // Sections.
    let section_count = ensure_count(r.read_array_count()?, "sections")?;
    let mut sections = Vec::with_capacity(section_count.min(1024));
    for _ in 0..section_count {
        let is_strip = r.read_i32()? != 0;
        let first_index = r.read_u16()? as u32;
        let _first_vertex = r.read_u16()?;
        let _last_vertex = r.read_u16()?;
        let _f_e = r.read_u16()?;
        let num_faces = r.read_u16()? as u32;
        sections.push(RawSection {
            is_strip,
            first_index,
            num_faces,
        });
    }

    // Serialized a second time (UPrimitive field duplicated in the stream).
    let _bounds2 = crate::assets::common::read_fbox(r)?;

    if pkg.header.uses_uc1_names() {
        // Unreal Championship 1 (Xbox, v119/lic=28..=30) writes 24 bytes of
        // quantization floats (VectorBase + VectorScale) before VertexStream.
        r.skip(24)?;
    }

    if pkg.header.is_uc2() {
        if pkg.header.licensee_version == 1 {
            return parse_static_mesh_xbox(export, r, bounds, sections, &section_materials);
        }
        // UC2 adds a quantization header (`is_uc2` guarantees version >= 135):
        // f120, VectorScale, four ints (>= 135) and VectorBase (>= 137).
        r.skip(12 + 12 + 16)?;
        if r.version >= 137 {
            r.skip(12)?;
        }
    }

    // Vertex stream: TArray<FStaticMeshVertex> + Revision.
    let vertex_count = ensure_count(r.read_array_count()?, "vertex stream")?;
    let mut vertices = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
        vertex_count,
        r.remaining(),
        24,
    ));
    for _ in 0..vertex_count {
        let position = r.read_fvector()?;
        let normal = r.read_fvector()?;
        vertices.push(RawVertex {
            position: [position.x, position.y, position.z],
            normal: [normal.x, normal.y, normal.z],
        });
    }
    let _vertex_revision = r.read_i32()?;

    // Color stream: TArray<FColor> + Revision (skipped).
    skip_color_stream(r)?;
    // Alpha stream: same.
    skip_color_stream(r)?;

    // UV streams: one TArray<FMeshUVFloat> + two ints per set.
    let uv_set_count = ensure_count(r.read_array_count()?, "UV streams")?;
    let mut uvs: Vec<Vec<[f32; 2]>> = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
        uv_set_count,
        r.remaining(),
        8,
    ));
    for _ in 0..uv_set_count {
        let count = ensure_count(r.read_array_count()?, "UV stream")?;
        let mut set = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
            count,
            r.remaining(),
            8,
        ));
        for _ in 0..count {
            let u = r.read_f32()?;
            let v = r.read_f32()?;
            set.push([u, v]);
        }
        let _f10 = r.read_i32()?;
        let _f1c = r.read_i32()?;
        uvs.push(set);
    }

    // Index buffers: TArray<uint16> + Revision each.
    let indices = read_index_stream(r)?;
    let _indices2 = read_index_stream(r)?;

    // Collision reference object (f108) — dropped.
    let _f108 = r.read_compact_index()?;

    // UC2 index buffers are triangle strips. A strip section's `NumFaces`
    // counts its triangles, so the strip spans `NumFaces + 2` indices (every
    // UC2 section checked runs exactly to the next section's `FirstIndex`).
    let (sections, indices) = if pkg.header.is_uc2() {
        strips_to_lists(&sections, &indices)
    } else {
        (sections, indices)
    };
    build_sectioned_mesh(
        export,
        bounds,
        &sections,
        &vertices,
        uvs.first().map(|v| &**v),
        &indices,
        &section_materials,
    )
}

/// Identify a streamed UC1 mesh by the virtual end offset retained in its
/// stripped raw-triangle array. The bounds and render streams are still inline.
pub(crate) fn read_uc1_linear_static_mesh(
    pkg: &Package,
    template: &ExportEntry,
    data: &[u8],
) -> Option<(i64, IrSkeletalMesh)> {
    let mut r = PkgReader::new(data, pkg);
    let props = crate::assets::common::read_property_list_ue12(&mut r, pkg).ok()?;
    let bounds = r.read_bytes(25).ok()?;
    r.skip(16).ok()?;
    let section_count = u64::try_from(r.read_compact_index().ok()?).ok()?;
    if section_count == 0
        || !props
            .iter()
            .any(|p| p.name == "Materials" && p.type_id == 9)
    {
        return None;
    }
    r.skip(section_count * 14).ok()?;
    if r.read_bytes(25).ok()? != bounds {
        return None;
    }
    r.seek(0).ok()?;
    let mesh = read_static_mesh(pkg, template, &mut r).ok()?;
    if mesh.indices.is_empty() {
        return None;
    }
    let triangles = u64::try_from(r.read_compact_index().ok()?).ok()?;
    // BR-Adrift records 92 bytes per collision triangle and two more bytes
    // before the raw-triangle lazy-array pointer.
    r.skip(triangles * 92 + 2).ok()?;
    let skip = i64::from(r.read_u32().ok()?);
    if r.read_i32().ok()? != 13 {
        return None;
    }
    let sections = u64::try_from(r.read_compact_index().ok()?).ok()?;
    if sections != section_count {
        return None;
    }
    // The virtual export ends after the per-section floats and two flags.
    r.skip(sections * 4 + 2).ok()?;
    Some((skip + 6 + 4 * sections as i64, mesh))
}

fn build_sectioned_mesh(
    export: &ExportEntry,
    bounds: FBox,
    sections: &[RawSection],
    vertices: &[RawVertex],
    uvs: Option<&[[f32; 2]]>,
    indices: &[u32],
    section_materials: &[i32],
) -> Result<IrSkeletalMesh> {
    let mut mesh = build_mesh(export, bounds, sections, vertices, uvs, indices)?;
    // One material slot per section (section i -> material i).
    mesh.materials = (0..sections.len())
        .map(|i| IrMeshMaterial {
            poly_flags: 0,
            texture_ref: section_materials.get(i).copied().unwrap_or(0),
            skin_index: i as i32,
        })
        .collect();
    Ok(mesh)
}

fn parse_static_mesh_xbox(
    export: &ExportEntry,
    r: &mut PkgReader<'_>,
    bounds: FBox,
    mut sections: Vec<RawSection>,
    section_materials: &[i32],
) -> Result<IrSkeletalMesh> {
    let scale = r.read_fvector()?;
    // Inverse scale and four strip/cache optimization flags.
    r.skip(12 + 16)?;
    let base = if r.version >= 137 {
        let offset = r.read_fvector()?;
        [offset.x, offset.y, offset.z]
    } else {
        [0.0; 3]
    };
    let scale = [scale.x, scale.y, scale.z];

    let mut uma = Vec::new();
    let name = &export.object_name;
    let source_dir = r.pkg().source_dir.as_deref();
    let stream = match read_xbox_array(r, 10)? {
        Some(bytes) => bytes,
        None => load_xbox_array(source_dir, &format!("{name}_VS"), 10, &mut uma)?,
    };
    let vertices: Vec<_> = stream
        .as_chunks::<10>()
        .0
        .iter()
        .map(|bytes| decode_xbox_vertex(bytes, scale, base))
        .collect();
    r.read_i32()?; // Vertex revision

    for _ in 0..2 {
        read_xbox_array(r, 4)?; // Color and alpha are unused by the mesh IR.
        r.read_i32()?;
    }
    let uv_count = ensure_count(r.read_array_count()?, "Xbox UV streams")?;
    let mut uvs = None;
    for index in 0..uv_count {
        let inline = read_xbox_array(r, 8)?;
        if index == 0 {
            let stream = match inline {
                Some(bytes) => bytes,
                None => load_xbox_array(source_dir, &format!("{name}_UV0"), 8, &mut uma)?,
            };
            uvs = Some(
                stream
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|bytes| {
                        [
                            f32::from_le_bytes(bytes[..4].try_into().unwrap()),
                            f32::from_le_bytes(bytes[4..].try_into().unwrap()),
                        ]
                    })
                    .collect::<Vec<_>>(),
            );
        }
        r.skip(8)?; // Coordinate index and revision
    }

    let mut indices = read_index_stream(r)?;
    if indices.is_empty() && r.version >= 151 {
        let mut bundle = Vec::new();
        for (i, section) in sections.iter_mut().enumerate() {
            section.first_index = indices.len() as u32;
            if section.num_faces == 0 {
                continue;
            }
            let resource = format!("{name}_{i}_pb");
            let count = section.num_faces as usize;
            let expected = if section.is_strip {
                count + 2
            } else {
                count * 3
            };
            if !bundle.is_empty() {
                if let Some(draw) = Bundle::parse(&bundle)?.indices(&resource, expected)? {
                    indices.extend(draw);
                    continue;
                }
            }
            bundle = open_xbox_bundle(source_dir, &resource, "_pb.xpr")?;
            let draw = Bundle::parse(&bundle)?
                .indices(&resource, expected)?
                .ok_or(ParseError::MissingExport { name: resource })?;
            indices.extend(draw);
        }
    }
    let (sections, indices) = strips_to_lists(&sections, &indices);
    build_sectioned_mesh(
        export,
        bounds,
        &sections,
        &vertices,
        uvs.as_deref(),
        &indices,
        section_materials,
    )
}

/// The v150 prototype keeps UMA streams inline. v151 added an int32 flag
/// before the array count and omits both count and bytes for external arrays.
fn read_xbox_array<'a>(r: &mut PkgReader<'a>, stride: usize) -> Result<Option<&'a [u8]>> {
    if r.version >= 151 {
        match r.read_i32()? {
            0 => {}
            1 => return Ok(None),
            _ => {
                return Err(ParseError::InvalidData {
                    offset: r.pos() - 4,
                    message: "invalid UC2 Xbox external stream flag".into(),
                });
            }
        }
    }
    let count = ensure_count(r.read_array_count()?, "Xbox stream")?;
    Ok(Some(r.read_bytes(count * stride)?))
}

fn open_xbox_bundle(
    source_dir: Option<&std::path::Path>,
    resource: &str,
    suffix: &str,
) -> Result<Vec<u8>> {
    let source_dir = source_dir.ok_or_else(|| {
        ParseError::Unsupported(format!(
            "UC2 Xbox resource {resource} requires the package's source directory"
        ))
    })?;
    find_mesh_bundle(source_dir, resource, suffix)
}

fn load_xbox_array<'a>(
    source_dir: Option<&std::path::Path>,
    name: &str,
    stride: usize,
    bytes: &'a mut Vec<u8>,
) -> Result<&'a [u8]> {
    if bytes.is_empty() || Bundle::parse(bytes)?.array(name, stride)?.is_none() {
        *bytes = open_xbox_bundle(source_dir, name, "_uma.xpr")?;
    }
    Bundle::parse(bytes)?
        .array(name, stride)?
        .ok_or_else(|| ParseError::MissingExport { name: name.into() })
}

fn decode_xbox_vertex(bytes: &[u8], scale: [f32; 3], base: [f32; 3]) -> RawVertex {
    let position = std::array::from_fn(|axis| {
        let i = axis * 2;
        let value = i16::from_le_bytes([bytes[i], bytes[i + 1]]);
        f32::from(value) / 32767.0 * scale[axis] + base[axis]
    });
    let packed = u32::from_le_bytes(bytes[6..10].try_into().unwrap());
    let normal = [
        ((packed << 21) as i32 >> 21) as f32 / 1023.0,
        ((packed << 10) as i32 >> 21) as f32 / 1023.0,
        (packed as i32 >> 22) as f32 / 511.0,
    ];
    RawVertex { position, normal }
}

/// Parses the pre-retail Unreal II (`v110`, `licensee == 1585`, e.g. `ImpactFX.u`)
/// inline `UStaticMesh` layout: no second `FBox`, inline section material
/// compact index, and 32-byte interleaved vertex stream `(pos, normal, uv)`.
fn parse_static_mesh_u2_early(
    export: &ExportEntry,
    r: &mut PkgReader<'_>,
    bounds: crate::assets::common::FBox,
    section_materials: &[i32],
) -> Result<IrSkeletalMesh> {
    let section_count = ensure_count(r.read_array_count()?, "sections")?;
    let mut sections = Vec::with_capacity(section_count.min(1024));
    let mut inline_materials = Vec::with_capacity(section_count.min(1024));
    for _ in 0..section_count {
        let first_index = r.read_u16()? as u32;
        let _first_vertex = r.read_u16()?;
        let _last_vertex = r.read_u16()?;
        let num_faces = r.read_u16()? as u32;
        let is_strip = r.read_i32()? != 0;
        let inline_mat = r.read_compact_index()?;
        sections.push(RawSection {
            is_strip,
            first_index,
            num_faces,
        });
        inline_materials.push(inline_mat);
    }

    let vertex_count = ensure_count(r.read_array_count()?, "vertex stream")?;
    let cap = crate::assets::common::safe_vec_capacity(vertex_count, r.remaining(), 32);
    let mut vertices = Vec::with_capacity(cap);
    let mut uvs = Vec::with_capacity(cap);
    for _ in 0..vertex_count {
        let position = r.read_fvector()?;
        let normal = r.read_fvector()?;
        let u = r.read_f32()?;
        let v = r.read_f32()?;
        vertices.push(RawVertex {
            position: [position.x, position.y, position.z],
            normal: [normal.x, normal.y, normal.z],
        });
        uvs.push([u, v]);
    }
    let _vertex_revision = r.read_i32()?;

    let indices = read_index_stream(r)?;
    let (sections, indices) = if sections.iter().any(|s| s.is_strip) {
        strips_to_lists(&sections, &indices)
    } else {
        (sections, indices)
    };
    let mut mesh = build_mesh(export, bounds, &sections, &vertices, Some(&uvs), &indices)?;
    mesh.materials = (0..sections.len())
        .map(|i| IrMeshMaterial {
            poly_flags: 0,
            texture_ref: inline_materials
                .get(i)
                .copied()
                .filter(|&m| m != 0)
                .or_else(|| section_materials.get(i).copied())
                .unwrap_or(0),
            skin_index: i as i32,
        })
        .collect();
    Ok(mesh)
}

/// Turn each strip section into a triangle list (flipping every other
/// triangle to keep winding and dropping degenerate ones), while passing
/// non-strip (`is_strip == false`) sections through as triangle lists.
fn strips_to_lists(sections: &[RawSection], strip: &[u32]) -> (Vec<RawSection>, Vec<u32>) {
    let mut out_sections = Vec::with_capacity(sections.len());
    let mut out = Vec::new();
    for sec in sections {
        let start = (sec.first_index as usize).min(strip.len());
        let first = out.len() as u32;
        if sec.is_strip {
            // A strip of N triangles has N + 2 indices.
            let end = start
                .saturating_add(sec.num_faces as usize + 2)
                .min(strip.len());
            for i in start..end.saturating_sub(2) {
                let (a, b, c) = (strip[i], strip[i + 1], strip[i + 2]);
                if a == b || b == c || a == c {
                    continue;
                }
                if (i - start).is_multiple_of(2) {
                    out.extend([a, b, c]);
                } else {
                    out.extend([b, a, c]);
                }
            }
        } else {
            let count = (sec.num_faces as usize)
                .saturating_mul(3)
                .min(strip.len().saturating_sub(start));
            let tris = count / 3;
            out.extend_from_slice(&strip[start..start + tris * 3]);
        }
        out_sections.push(RawSection {
            is_strip: false,
            first_index: first,
            num_faces: (out.len() as u32 - first) / 3,
        });
    }
    (out_sections, out)
}

fn skip_color_stream(r: &mut PkgReader<'_>) -> Result<()> {
    let count = ensure_count(r.read_array_count()?, "color stream")?;
    r.skip((count * 4) as u64)?; // FColor = 4 bytes
    r.read_i32()?; // Revision
    Ok(())
}

fn read_index_stream(r: &mut PkgReader<'_>) -> Result<Vec<u32>> {
    let count = ensure_count(r.read_array_count()?, "index stream")?;
    let mut out = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
        count,
        r.remaining(),
        2,
    ));
    for _ in 0..count {
        out.push(r.read_u16()? as u32);
    }
    r.read_i32()?; // Revision
    Ok(out)
}

fn build_mesh(
    export: &ExportEntry,
    bounds: crate::assets::common::FBox,
    sections: &[RawSection],
    vertices: &[RawVertex],
    uvs: Option<&[[f32; 2]]>,
    indices: &[u32],
) -> Result<IrSkeletalMesh> {
    let mut mesh = IrSkeletalMesh::new(export.object_name.clone());
    mesh.meters_per_uu = crate::ir::METERS_PER_UU_UE1_UE2;

    for (i, v) in vertices.iter().enumerate() {
        let uv = uvs.and_then(|s| s.get(i)).copied().unwrap_or([0.0, 0.0]);
        let mut ir = IrVertex::new(v.position, uv);
        ir.normal = v.normal;
        mesh.add_vertex(ir);
    }

    // Sections map to material slots by order (section i -> material i).
    for (i, sec) in sections.iter().enumerate() {
        let start = (sec.first_index as usize).min(indices.len());
        let mut count = (sec.num_faces as usize * 3).min(indices.len().saturating_sub(start));
        count -= count % 3;
        if count == 0 {
            continue;
        }
        // Material index = section order.
        let material_index = i as i32;
        mesh.sections.push(IrMeshSection {
            material_index,
            first_index: start as u32,
            index_count: count as u32,
        });
    }

    // Keep the full index buffer so standalone-mesh export can address it.
    mesh.indices = indices.to_vec();

    if mesh.vertices.is_empty() {
        return Err(ParseError::EmptyAsset(format!(
            "empty static mesh: UE2 StaticMesh {} has no vertices or triangles (saved empty, nothing to convert)",
            export.object_name
        )));
    }
    if bounds.is_valid != 0 {
        let dx = (bounds.max.x - bounds.min.x).abs();
        let dy = (bounds.max.y - bounds.min.y).abs();
        let dz = (bounds.max.z - bounds.min.z).abs();
        if dx <= 1e-6 && dy <= 1e-6 && dz <= 1e-6 {
            let all_collapsed = vertices.iter().all(|v| {
                (v.position[0] - bounds.min.x).abs() <= 1e-5
                    && (v.position[1] - bounds.min.y).abs() <= 1e-5
                    && (v.position[2] - bounds.min.z).abs() <= 1e-5
            });
            if all_collapsed {
                return Err(ParseError::EmptyAsset(format!(
                    "empty static mesh: UE2 StaticMesh {} has zero-size geometry (saved empty, nothing to convert)",
                    export.object_name
                )));
            }
        }
    }
    // A misread layout can still "succeed" (e.g. 31 vertices and no
    // triangles); report that instead of exporting a broken mesh.
    let indexed = mesh.sections.iter().flat_map(|s| {
        let start = s.first_index as usize;
        &mesh.indices[start..start + s.index_count as usize]
    });
    if mesh.sections.is_empty() || indexed.clone().any(|&i| i as usize >= vertices.len()) {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!(
                "UE2 StaticMesh {} misread: {} vertices but {} (layout not understood)",
                export.object_name,
                vertices.len(),
                if mesh.sections.is_empty() {
                    "no triangles"
                } else {
                    "indices past the vertex stream"
                }
            ),
        });
    }

    Ok(mesh)
}
/// The `Material` object ref (raw package index) of each `Materials` entry.
fn materials_from_props(pkg: &Package, props: &[crate::assets::common::Ue12Property]) -> Vec<i32> {
    let Some(list) = props
        .iter()
        .find(|p| p.name == "Materials" && p.type_id == 9)
    else {
        return Vec::new();
    };
    let mut r = PkgReader::new(&list.value, pkg);
    let Ok(count) = r.read_compact_index() else {
        return Vec::new();
    };
    let count = count.clamp(0, 256) as usize;
    let entries = &list.value[r.pos() as usize..];
    let packed = || {
        let mut r = PkgReader::new(entries, pkg);
        let mut out = Vec::new();
        for _ in 0..count {
            let (Ok(_flag), Ok(material)) = (r.read_u8(), r.read_compact_index()) else {
                break;
            };
            out.push(material);
        }
        out
    };
    if pkg.header.is_unreal2()
        || pkg.header.uses_uc1_names()
        || crate::assets::common::is_ut2003_prerelease(pkg)
    {
        return packed();
    }
    let mut out = Vec::new();
    for _ in 0..count {
        let Ok(fields) = crate::assets::common::read_property_list_ue12(&mut r, pkg) else {
            break;
        };
        let material = fields
            .iter()
            .find(|f| f.name == "Material")
            .and_then(|f| f.as_object())
            .map_or(0, |o| o.to_raw());
        out.push(material);
    }
    // Packed entries can resemble a partial list of valid tags.
    if pkg.header.version < 118
        && pkg.header.licensee_version == 0
        && (out.len() != count || r.remaining() != 0)
    {
        return packed();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_ue2_materials_are_a_flag_byte_then_a_material_index() {
        let mut pkg =
            Package::parse(&crate::package::build_minimal_ue1_package()).expect("fixture parses");
        pkg.header.generation = crate::package::EngineGeneration::Ue2;
        pkg.names[0].name = "None".into();
        pkg.names[1].name = "Material".into();
        // Unreal II AtlantisM.usx `Bed`-style list: 2 entries, imports 144 and 3.
        let prop = crate::assets::common::Ue12Property {
            name: "Materials".into(),
            type_id: 9,
            struct_name: None,
            array_index: 0,
            value: vec![0x02, 0x01, 0xd1, 0x02, 0x01, 0x84],
            bool_value: false,
            int32_indices: false,
        };
        for (version, licensee) in [(110, 2481), (117, 25), (119, 25), (115, 0)] {
            pkg.header.version = version;
            pkg.header.licensee_version = licensee;
            assert_eq!(
                materials_from_props(&pkg, std::slice::from_ref(&prop)),
                [-145, -4]
            );
        }
        let mut early = prop;
        early.value = vec![2, 1, 5, 1, 0]; // first tagged read would return export 1
        assert_eq!(
            materials_from_props(&pkg, std::slice::from_ref(&early)),
            [5, 0]
        );
        early.value = vec![1, 0, 0x84];
        for version in 115..=117 {
            pkg.header.version = version;
            assert_eq!(
                materials_from_props(&pkg, std::slice::from_ref(&early)),
                [-4]
            );
        }
        pkg.header.version = 115;
        early.value = vec![1, 1, 5, 0x84, 0]; // tagged Material, then None
        assert_eq!(materials_from_props(&pkg, &[early]), [-4]);
    }

    #[test]
    fn static_mesh_keeps_only_complete_triangles() {
        let pkg = Package::parse(&crate::package::build_minimal_ue1_package()).unwrap();
        let secs = [RawSection {
            is_strip: false,
            first_index: 0,
            num_faces: 2,
        }];
        let verts = [0.0, 1.0, 2.0].map(|x| RawVertex {
            position: [x, 0.0, 0.0],
            normal: [0.0, 0.0, 1.0],
        });
        let read = |indices: &[u32]| {
            build_mesh(
                &pkg.exports[0],
                Default::default(),
                &secs,
                &verts,
                None,
                indices,
            )
        };
        assert!(matches!(read(&[0, 1]), Err(ParseError::InvalidData { .. })));
        assert_eq!(read(&[0, 1, 2, 0]).unwrap().sections[0].index_count, 3);
    }

    #[test]
    fn strips_to_lists_handles_strip_and_triangle_list_sections() {
        let sections = [
            RawSection {
                is_strip: true,
                first_index: 0,
                num_faces: 2,
            },
            RawSection {
                is_strip: false,
                first_index: 4,
                num_faces: 2,
            },
        ];
        // Strip of 2 triangles: [0, 1, 2, 3] -> (0,1,2), (2,1,3).
        // List: [4, 5, 6, 7, 8, 9] -> unchanged.
        let indices = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
        let (out_secs, out_idx) = strips_to_lists(&sections, &indices);
        assert_eq!(out_secs.len(), 2);
        assert_eq!((out_secs[0].first_index, out_secs[0].num_faces), (0, 2));
        assert_eq!((out_secs[1].first_index, out_secs[1].num_faces), (6, 2));
        assert_eq!(out_idx, vec![0, 1, 2, 2, 1, 3, 4, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn strips_to_lists_keeps_the_last_two_indices_of_each_strip() {
        // A UC2 flat plane: one strip section, NumFaces 2, four indices.
        // Reading only NumFaces indices left it with no triangles at all.
        let sections = [RawSection {
            is_strip: true,
            first_index: 0,
            num_faces: 2,
        }];
        let (out_secs, out_idx) = strips_to_lists(&sections, &[1, 2, 0, 3]);
        assert_eq!(out_secs[0].num_faces, 2);
        assert_eq!(out_idx, vec![1, 2, 0, 0, 2, 3]);
    }

    #[test]
    fn early_unreal2_static_mesh_reads_inline_sections_and_interleaved_vertices() {
        let mut pkg =
            Package::parse(&crate::package::build_minimal_ue1_package()).expect("fixture parses");
        pkg.header.generation = crate::package::EngineGeneration::Ue2;
        pkg.header.version = 110;
        pkg.header.licensee_version = 1585;
        pkg.names = vec![crate::package::NameTableEntry {
            name: "None".into(),
            ..Default::default()
        }];

        let mut data = Vec::new();
        data.push(0); // None property terminator
        data.extend_from_slice(&[0u8; 25 + 16]); // FBox + FSphere
        data.push(1); // 1 section
        data.extend_from_slice(&0u16.to_le_bytes()); // first_index
        data.extend_from_slice(&0u16.to_le_bytes()); // first_vertex
        data.extend_from_slice(&2u16.to_le_bytes()); // last_vertex
        data.extend_from_slice(&1u16.to_le_bytes()); // num_faces
        data.extend_from_slice(&0i32.to_le_bytes()); // is_strip = false
        data.push(5); // inline_mat compact index = 5

        data.push(3); // 3 vertices
        for (px, u) in [(0.0f32, 0.0f32), (1.0, 0.5), (0.0, 1.0)] {
            for f in [px, 0.0, 0.0, 0.0, 0.0, 1.0, u, 0.25] {
                data.extend_from_slice(&f.to_le_bytes());
            }
        }
        data.extend_from_slice(&1i32.to_le_bytes()); // vertex revision

        data.push(3); // 3 indices
        for idx in [0u16, 1, 2] {
            data.extend_from_slice(&idx.to_le_bytes());
        }
        data.extend_from_slice(&1i32.to_le_bytes()); // index revision

        let export = ExportEntry {
            class: crate::package::ObjectRef::Null,
            super_field: crate::package::ObjectRef::Null,
            archetype: crate::package::ObjectRef::Null,
            outer: crate::package::ObjectRef::Null,
            object_name: "StaticMesh1".into(),
            flags: 0,
            serial_size: data.len() as i64,
            serial_offset: 0,
        };
        let mesh = parse_static_mesh(&pkg, &export, &data).expect("v110/1585 StaticMesh parses");
        assert_eq!(mesh.vertices.len(), 3);
        assert_eq!(mesh.indices, vec![0, 1, 2]);
        assert!((mesh.vertices[1].uv[0] - 0.5).abs() < 1e-6);
        assert_eq!(mesh.materials[0].texture_ref, 5);
    }

    #[test]
    fn build_mesh_flags_zero_extent_bounds_only_when_box_and_vertices_both_collapse() {
        let export = ExportEntry {
            class: crate::package::ObjectRef::Null,
            super_field: crate::package::ObjectRef::Null,
            archetype: crate::package::ObjectRef::Null,
            outer: crate::package::ObjectRef::Null,
            object_name: "StaticMesh0".into(),
            flags: 0,
            serial_size: 0,
            serial_offset: 0,
        };
        let secs = [RawSection {
            is_strip: false,
            first_index: 0,
            num_faces: 1,
        }];
        let mk_vert = || RawVertex {
            position: [0.0; 3],
            normal: [0.0, 0.0, 1.0],
        };
        let zeros = [mk_vert(), mk_vert(), mk_vert()];
        let zero_box = crate::assets::common::FBox {
            min: crate::package::primitives::FVector {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            max: crate::package::primitives::FVector {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            is_valid: 1,
        };
        let err = build_mesh(&export, zero_box, &secs, &zeros, None, &[0, 1, 2])
            .unwrap_err()
            .to_string();
        assert!(err.contains("saved empty"), "got: {err}");

        // Non-zero FBox with collapsed vertices must NOT masquerade as "saved empty".
        let nonzero_box = crate::assets::common::FBox {
            min: crate::package::primitives::FVector {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            max: crate::package::primitives::FVector {
                x: 10.0,
                y: 10.0,
                z: 10.0,
            },
            is_valid: 1,
        };
        assert!(build_mesh(&export, nonzero_box, &secs, &zeros, None, &[0, 1, 2]).is_ok());
    }

    #[test]
    fn uc1_xbox_static_mesh_skips_24_byte_quantization_header() {
        let mut pkg =
            Package::parse(&crate::package::build_minimal_ue1_package()).expect("fixture parses");
        pkg.header.generation = crate::package::EngineGeneration::Ue2;
        pkg.header.version = 119;
        pkg.header.licensee_version = 30;
        pkg.names = vec![crate::package::NameTableEntry {
            name: "None".into(),
            ..Default::default()
        }];

        let mut data = Vec::new();
        data.push(0); // None property terminator
        data.extend_from_slice(&[0u8; 25 + 16]); // FBox + FSphere
        data.push(1); // 1 section
        data.extend_from_slice(&0i32.to_le_bytes()); // is_strip = false
        data.extend_from_slice(&0u16.to_le_bytes()); // first_index
        data.extend_from_slice(&0u16.to_le_bytes()); // first_vertex
        data.extend_from_slice(&2u16.to_le_bytes()); // last_vertex
        data.extend_from_slice(&0u16.to_le_bytes()); // f_e
        data.extend_from_slice(&1u16.to_le_bytes()); // num_faces
        data.extend_from_slice(&[0u8; 25]); // bounds2
        data.extend_from_slice(&[0u8; 24]); // UC1 quantization floats

        data.push(3); // 3 vertices
        for pos in [[0.0f32, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]] {
            for f in [pos[0], pos[1], pos[2], 0.0, 0.0, 1.0] {
                data.extend_from_slice(&f.to_le_bytes());
            }
        }
        data.extend_from_slice(&4i32.to_le_bytes()); // vertex revision
        data.push(0);
        data.extend_from_slice(&4i32.to_le_bytes()); // color stream empty + rev
        data.push(0);
        data.extend_from_slice(&4i32.to_le_bytes()); // alpha stream empty + rev
        data.push(0); // uv_set_count = 0
        data.push(3); // 3 indices
        for idx in [0u16, 1, 2] {
            data.extend_from_slice(&idx.to_le_bytes());
        }
        data.extend_from_slice(&4i32.to_le_bytes()); // index1 revision
        data.push(0);
        data.extend_from_slice(&4i32.to_le_bytes()); // index2 stream empty + rev
        data.push(0); // f108 collision ref

        let export = ExportEntry {
            class: crate::package::ObjectRef::Null,
            super_field: crate::package::ObjectRef::Null,
            archetype: crate::package::ObjectRef::Null,
            outer: crate::package::ObjectRef::Null,
            object_name: "Bars_01".into(),
            flags: 0,
            serial_size: data.len() as i64,
            serial_offset: 0,
        };
        let mesh = parse_static_mesh(&pkg, &export, &data).expect("UC1 StaticMesh parses");
        assert_eq!(mesh.vertices.len(), 3);
        assert_eq!(mesh.indices, vec![0, 1, 2]);
    }

    #[test]
    fn uc1_xbox_static_mesh_reads_binary_materials_without_tagged_walk_drift() {
        let mut pkg =
            Package::parse(&crate::package::build_minimal_ue1_package()).expect("fixture parses");
        pkg.header.generation = crate::package::EngineGeneration::Ue2;
        pkg.header.version = 119;
        pkg.header.licensee_version = 30;
        pkg.names = vec![
            crate::package::NameTableEntry {
                name: "None".into(),
                ..Default::default()
            },
            crate::package::NameTableEntry {
                name: "Materials".into(),
                ..Default::default()
            },
        ];

        // Materials ArrayProperty (type=9, size-encoding=5 -> u8 DataSize):
        // 3 native entries: [01 95, 01 87, 01 89] (count=3 + 6 bytes = 7 bytes)
        // CompactIndex 0x95 = -(0x15) = -21, 0x87 = -7, 0x89 = -9.
        let mut data = Vec::new();
        data.push(0x01); // name index 1 ("Materials")
        data.push((5 << 4) | 9); // info: size_type=5 (1-byte size), type_id=9 (ArrayProperty)
        data.push(7); // DataSize = 7
        data.extend_from_slice(&[3, 0x01, 0x95, 0x01, 0x87, 0x01, 0x89]);
        data.push(0); // None property terminator
        data.extend_from_slice(&[0u8; 25 + 16]); // FBox + FSphere
        data.push(3); // 3 sections (one per material)
        for _ in 0..3 {
            data.extend_from_slice(&0i32.to_le_bytes()); // is_strip = false
            data.extend_from_slice(&0u16.to_le_bytes()); // first_index
            data.extend_from_slice(&0u16.to_le_bytes()); // first_vertex
            data.extend_from_slice(&2u16.to_le_bytes()); // last_vertex
            data.extend_from_slice(&0u16.to_le_bytes()); // f_e
            data.extend_from_slice(&1u16.to_le_bytes()); // num_faces
        }
        data.extend_from_slice(&[0u8; 25]); // bounds2
        data.extend_from_slice(&[0u8; 24]); // UC1 quantization floats

        data.push(3); // 3 vertices
        for pos in [[0.0f32, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]] {
            for f in [pos[0], pos[1], pos[2], 0.0, 0.0, 1.0] {
                data.extend_from_slice(&f.to_le_bytes());
            }
        }
        data.extend_from_slice(&4i32.to_le_bytes()); // vertex revision
        data.push(0);
        data.extend_from_slice(&4i32.to_le_bytes()); // color stream empty + rev
        data.push(0);
        data.extend_from_slice(&4i32.to_le_bytes()); // alpha stream empty + rev
        data.push(0); // uv_set_count = 0
        data.push(3); // 3 indices
        for idx in [0u16, 1, 2] {
            data.extend_from_slice(&idx.to_le_bytes());
        }
        data.extend_from_slice(&4i32.to_le_bytes()); // index1 revision
        data.push(0);
        data.extend_from_slice(&4i32.to_le_bytes()); // index2 stream empty + rev
        data.push(0); // f108 collision ref

        let export = ExportEntry {
            class: crate::package::ObjectRef::Null,
            super_field: crate::package::ObjectRef::Null,
            archetype: crate::package::ObjectRef::Null,
            outer: crate::package::ObjectRef::Null,
            object_name: "MonitorA".into(),
            flags: 0,
            serial_size: data.len() as i64,
            serial_offset: 0,
        };
        let mesh = parse_static_mesh(&pkg, &export, &data).expect("UC1 binary Materials parses");
        let mat_refs: Vec<i32> = mesh.materials.iter().map(|m| m.texture_ref).collect();
        assert_eq!(mat_refs, vec![-21, -7, -9]);
    }
}

#[cfg(test)]
mod xbox_tests {
    use super::*;

    #[test]
    fn unpacks_xbox_position_and_signed_normal() {
        let mut bytes = Vec::new();
        for axis in [-32767i16, 0, 32767] {
            bytes.extend(axis.to_le_bytes());
        }
        let normal = 1023u32 | (1025 << 11) | (511 << 22);
        bytes.extend(normal.to_le_bytes());
        let vertex = decode_xbox_vertex(&bytes, [8.0, 10.0, 12.0], [1.0, 2.0, 3.0]);
        assert_eq!(vertex.position, [-7.0, 2.0, 15.0]);
        assert_eq!(vertex.normal, [1.0, -1.0, 1.0]);
    }
}
