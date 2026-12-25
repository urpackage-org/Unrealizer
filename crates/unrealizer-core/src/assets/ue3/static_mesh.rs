// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE3 `UStaticMesh` deserialization (UEViewer `UnMesh3.cpp`
//! `UStaticMesh3::Serialize` / `FStaticMeshLODModel3`), package versions
//! 472..=868 (UT3 is 512, UDK is 868).
//!
//! Layout: tagged properties, `Bounds`, `BodySetup`, bulk `kDOPNodes`, bulk
//! `kDOPTriangles` (v0, v1, v2, material as int16: the collision mesh),
//! `InternalVersion`, a name array (InternalVersion >= 17 below ArVer 593),
//! then `TArray<FStaticMeshLODModel3>`. Only LOD 0 is read.

use crate::assets::common::{export_reader, safe_vec_capacity, PkgReader};
use crate::error::{ParseError, Result};
use crate::ir::{IrMeshMaterial, IrMeshSection, IrSkeletalMesh, IrVertex};
use crate::package::{ExportEntry, Package};

use super::material::{export_bytes, tagged, tagged_len, Tagged};
use super::props;

/// A UE3 static mesh: render geometry, the kDOP collision triangles
/// (indices into the same vertex list) and the simple collision shapes of
/// its `RB_BodySetup`.
pub struct Ue3StaticMesh {
    pub mesh: IrSkeletalMesh,
    pub collision: Vec<[u32; 3]>,
    pub hulls: Vec<ConvexHull>,
}

/// One simple collision shape as a closed triangle mesh in mesh space:
/// a `KConvexElem` as stored, a `KBoxElem` as its 8 corners.
#[derive(Debug, Clone, PartialEq)]
pub struct ConvexHull {
    pub vertices: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
}

pub fn parse_static_mesh(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Result<Ue3StaticMesh> {
    let version = pkg.header.version;
    if !(472..=868).contains(&version) {
        return Err(ParseError::Unsupported(format!(
            "UE3 StaticMesh for package version {version} (only 472..=868 is implemented)"
        )));
    }
    let mut r = export_reader(pkg, export, data)?;
    props::skip_net_index(&mut r)?;
    while let Some(tag) = props::read_tag(&mut r, pkg)? {
        props::skip_value(&mut r, &tag)?;
    }

    r.skip(28)?; // Bounds: FBoxSphereBounds
    let body_setup = r.read_i32()?;
    if version >= 770 {
        r.skip(24)?; // FkDOPBounds RootBound (min + max)
    }
    skip_bulk(&mut r)?; // kDOPNodes
    let tri_size = r.read_i32()?;
    let tri_count = count(&mut r)?;
    if tri_count > 0 && tri_size != 8 {
        return Err(bad(
            &r,
            format!("kDOP triangle size {tri_size}, expected 8"),
        ));
    }
    let mut collision = Vec::with_capacity(safe_vec_capacity(tri_count, r.remaining(), 8));
    for _ in 0..tri_count {
        let v = [r.read_u16()?, r.read_u16()?, r.read_u16()?];
        let _material = r.read_u16()?;
        collision.push(v.map(u32::from));
    }
    let internal_version = r.read_i32()?;
    if internal_version >= 17 && version < 593 {
        let names = count(&mut r)?;
        r.skip(names as u64 * 8)?;
    }
    if version >= 823 {
        let unk_flag = r.read_i32()?;
        if unk_flag != 0 {
            return Err(ParseError::Unsupported(
                "UE3 StaticMesh with extra unkLod (unkFlag != 0) is not supported yet".into(),
            ));
        }
        let extra_count = count(&mut r)?;
        let elem_bytes = if version < 829 { 4 } else { 7 }; // i32 vs FStaticMeshUnk5
        r.skip(extra_count as u64 * elem_bytes)?;
        let _f74 = r.read_i32()?;
    }
    if version >= 859 {
        let _unk859 = r.read_i32()?;
    }
    if count(&mut r)? == 0 {
        return Err(bad(&r, "static mesh has no LODs".into()));
    }

    // ---- FStaticMeshLODModel3 (LOD 0) ----
    skip_bulk_data(&mut r)?;
    let section_count = count(&mut r)?;
    let is_ut3_xbox360 = pkg.is_ut3_xbox360();
    let mut sections = Vec::with_capacity(safe_vec_capacity(section_count, r.remaining(), 16));
    for _ in 0..section_count {
        let material = r.read_i32()?;
        let _f10 = r.read_i32()?;
        let _f14 = r.read_i32()?;
        if version >= 473 {
            let _shadow = r.read_i32()?;
        }
        let first_index = r.read_i32()?;
        let num_faces = r.read_i32()?;
        let _first_vertex = r.read_i32()?;
        let _last_vertex = r.read_i32()?;
        if version >= 492 {
            let _index = r.read_i32()?;
        }
        if version >= 514 && !is_ut3_xbox360 {
            // f30: TArray<TArray<int>[2]>-like pairs; count of int pairs.
            let n = count(&mut r)?;
            r.skip(n as u64 * 8)?;
        }
        if version >= 618 && !is_ut3_xbox360 && r.read_u8()? != 0 {
            return Err(ParseError::Unsupported(
                "UE3 StaticMesh PS3 section payload is not supported yet".into(),
            ));
        }
        sections.push((material, first_index, num_faces));
    }

    // Vertex stream: VertexSize, NumVerts, bulk FVector.
    let _vertex_size = r.read_i32()?;
    let _num_verts = r.read_i32()?;
    let elem = r.read_i32()?;
    let n = count(&mut r)?;
    if elem != 12 {
        return Err(bad(&r, format!("vertex element size {elem}, expected 12")));
    }
    let mut positions = Vec::with_capacity(safe_vec_capacity(n, r.remaining(), 12));
    for _ in 0..n {
        let v = r.read_fvector()?;
        positions.push([v.x, v.y, v.z]);
    }

    // UV stream: NumTexCoords, ItemSize, NumVerts, bUseFullPrecisionUVs,
    // bulk items (normals, color below 615, UVs).
    let num_uv = r.read_i32()?;
    let _item_size = r.read_i32()?;
    let _uv_verts = r.read_i32()?;
    let full = if version >= 474 {
        r.read_i32()? != 0
    } else {
        true
    };
    let normals: i32 = if version < 477 { 12 } else { 8 };
    let color: i32 = if (434..615).contains(&version) { 4 } else { 0 };
    let uv_size: i32 = if full { 8 } else { 4 };
    let elem = r.read_i32()?;
    let uv_count = count(&mut r)?;
    if !(1..=8).contains(&num_uv) || elem != normals + color + uv_size * num_uv {
        return Err(bad(&r, format!("UV item size {elem} for {num_uv} UV sets")));
    }
    if uv_count != positions.len() {
        return Err(bad(
            &r,
            format!("{uv_count} UV items for {} vertices", positions.len()),
        ));
    }
    let mut mesh = IrSkeletalMesh::new(export.object_name.clone());
    mesh.meters_per_uu = crate::ir::METERS_PER_UU_UE3;
    for pos in &positions {
        let _tangent = r.read_u32()?;
        if version < 477 {
            r.read_u32()?;
        }
        let normal = r.read_u32()?;
        r.skip(color as u64)?;
        let mut uv = [0.0; 2];
        for i in 0..num_uv {
            let (u, v) = if full {
                (r.read_f32()?, r.read_f32()?)
            } else {
                (half(r.read_u16()?), half(r.read_u16()?))
            };
            if i == 0 {
                uv = [u, v];
            }
        }
        let mut vertex = IrVertex::new(*pos, uv);
        vertex.normal = unpack_normal(normal);
        mesh.add_vertex(vertex);
    }
    if version >= 615 {
        let _item = r.read_i32()?;
        if r.read_i32()? != 0 {
            skip_bulk(&mut r)?; // color stream
        }
    }
    if version < 686 {
        let _item = r.read_i32()?;
        let _n = r.read_i32()?;
        skip_bulk(&mut r)?; // shadow volume stream
    }
    let _num_verts = r.read_i32()?;
    let elem = r.read_i32()?;
    let index_count = count(&mut r)?;
    let indices = match elem {
        2 => {
            let mut out = Vec::with_capacity(safe_vec_capacity(index_count, r.remaining(), 2));
            for _ in 0..index_count {
                out.push(r.read_u16()? as u32);
            }
            out
        }
        4 => {
            let mut out = Vec::with_capacity(safe_vec_capacity(index_count, r.remaining(), 4));
            for _ in 0..index_count {
                out.push(r.read_u32()?);
            }
            out
        }
        _ => {
            return Err(bad(
                &r,
                format!("index element size {elem}, expected 2 or 4"),
            ))
        }
    };

    // Sections become material slots (in section order) over index runs.
    for (slot, &(material, first, faces)) in sections.iter().enumerate() {
        mesh.materials.push(IrMeshMaterial {
            texture_ref: material,
            skin_index: slot as i32,
            ..Default::default()
        });
        let start = first.max(0) as usize;
        let end = start
            .saturating_add((faces.max(0) as usize).saturating_mul(3))
            .min(indices.len());
        let lo = start.min(end);
        let len = (end - lo) / 3 * 3;
        if mesh.indices.len().saturating_add(len) > indices.len().saturating_mul(4) {
            return Err(bad(&r, "excessive static mesh section overlap".into()));
        }
        let first_index = mesh.indices.len() as u32;
        mesh.indices.extend_from_slice(&indices[lo..lo + len]);
        if mesh.indices.len() as u32 == first_index {
            continue; // an empty section (NumFaces 0) keeps only its slot
        }
        mesh.sections.push(IrMeshSection {
            material_index: slot as i32,
            first_index,
            index_count: mesh.indices.len() as u32 - first_index,
        });
    }
    let vertex_count = mesh.vertices.len() as u32;
    if mesh.indices.iter().any(|&i| i >= vertex_count) {
        return Err(bad(&r, "index out of range".into()));
    }
    collision.retain(|t| t.iter().all(|&i| i < vertex_count));
    let hulls = body_setup_hulls(pkg, data, body_setup);
    Ok(Ue3StaticMesh {
        mesh,
        collision,
        hulls,
    })
}

/// The convex and box elements of `RB_BodySetup` export `reference`
/// (`AggGeom`, UEViewer/UE3 `FKAggregateGeom`). Sphere and capsule
/// elements are not converted.
fn body_setup_hulls(pkg: &Package, data: &[u8], reference: i32) -> Vec<ConvexHull> {
    let Some(bytes) = export_bytes(pkg, data, reference) else {
        return Vec::new();
    };
    let Some(tags) = bytes.get(4..).and_then(|b| tagged(pkg, b)) else {
        return Vec::new(); // skip NetIndex, then the tag list
    };
    let Some((_, agg)) = tags.iter().find(|(t, _)| t.name == "AggGeom") else {
        return Vec::new();
    };
    let mut hulls = Vec::new();
    for (tag, payload) in tagged(pkg, agg).unwrap_or_default() {
        let elements = struct_array(pkg, payload);
        match tag.name.as_str() {
            "ConvexElems" => hulls.extend(
                elements
                    .iter()
                    .filter_map(|e| convex_hull(e, pkg.reverse_bytes)),
            ),
            "BoxElems" => hulls.extend(
                elements
                    .iter()
                    .filter_map(|e| box_hull(e, pkg.reverse_bytes)),
            ),
            _ => {}
        }
    }
    hulls
}

fn read_i32_endian(bytes: [u8; 4], big_endian: bool) -> i32 {
    if big_endian {
        i32::from_be_bytes(bytes)
    } else {
        i32::from_le_bytes(bytes)
    }
}

/// The elements of an array-of-structs payload, each a tagged list.
fn struct_array<'a>(pkg: &Package, payload: &'a [u8]) -> Vec<Tagged<'a>> {
    let mut out = Vec::new();
    let Some(n) = payload
        .get(..4)
        .map(|b| read_i32_endian(b.try_into().unwrap(), pkg.reverse_bytes))
    else {
        return out;
    };
    let mut rest = &payload[4..];
    for _ in 0..n.clamp(0, 10_000) {
        let Some((tags, len)) = tagged_len(pkg, rest) else {
            break;
        };
        out.push(tags);
        rest = &rest[len.min(rest.len())..];
    }
    out
}

fn field<'a>(tags: &Tagged<'a>, name: &str) -> Option<&'a [u8]> {
    tags.iter().find(|(t, _)| t.name == name).map(|(_, p)| *p)
}

fn f32s(bytes: &[u8], big_endian: bool) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&raw| {
            if big_endian {
                f32::from_be_bytes(raw)
            } else {
                f32::from_le_bytes(raw)
            }
        })
        .collect()
}

/// `KConvexElem`: `VertexData` (array of FVector) and `FaceTriData`
/// (array of int, three per triangle).
fn convex_hull(tags: &Tagged<'_>, big_endian: bool) -> Option<ConvexHull> {
    let vertices: Vec<[f32; 3]> = f32s(field(tags, "VertexData")?.get(4..)?, big_endian)
        .as_chunks::<3>()
        .0
        .to_vec();
    let indices: Vec<u32> = field(tags, "FaceTriData")?
        .get(4..)?
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&raw| {
            if big_endian {
                u32::from_be_bytes(raw)
            } else {
                u32::from_le_bytes(raw)
            }
        })
        .collect();
    let triangles: Vec<[u32; 3]> = indices
        .as_chunks::<3>()
        .0
        .iter()
        .copied()
        .filter(|t| t.iter().all(|&i| (i as usize) < vertices.len()))
        .collect();
    (!triangles.is_empty()).then_some(ConvexHull {
        vertices,
        triangles,
    })
}

/// `KBoxElem`: transform `TM` (FMatrix, rows X/Y/Z axes then origin) and
/// full extents `X`, `Y`, `Z`.
fn box_hull(tags: &Tagged<'_>, big_endian: bool) -> Option<ConvexHull> {
    let m = f32s(field(tags, "TM")?, big_endian);
    if m.len() != 16 {
        return None;
    }
    let extent = |name| field(tags, name).and_then(|p| f32s(p, big_endian).first().copied());
    let half = [extent("X")? / 2.0, extent("Y")? / 2.0, extent("Z")? / 2.0];
    let vertices = (0..8)
        .map(|corner| {
            let local: [f32; 3] = std::array::from_fn(|k| {
                if corner >> k & 1 == 1 {
                    half[k]
                } else {
                    -half[k]
                }
            });
            std::array::from_fn(|c| {
                // Tagged TM rows store W before X, Y and Z.
                let c = c + 1;
                local[0] * m[c] + local[1] * m[4 + c] + local[2] * m[8 + c] + m[12 + c]
            })
        })
        .collect();
    // Corner bit k set = +half on axis k.
    const FACES: [[u32; 4]; 6] = [
        [0, 2, 6, 4],
        [1, 5, 7, 3],
        [0, 4, 5, 1],
        [2, 3, 7, 6],
        [0, 1, 3, 2],
        [4, 6, 7, 5],
    ];
    let triangles = FACES
        .iter()
        .flat_map(|&[a, b, c, d]| [[a, b, c], [a, c, d]])
        .collect();
    Some(ConvexHull {
        vertices,
        triangles,
    })
}

fn count(r: &mut PkgReader<'_>) -> Result<usize> {
    let n = r.read_i32()?;
    if !(0..=50_000_000).contains(&n) || (n as usize) > r.remaining() {
        return Err(bad(r, format!("implausible array count {n}")));
    }
    Ok(n as usize)
}

/// Skip a `BulkSerialize`d array: ElementSize, count, payload.
fn skip_bulk(r: &mut PkgReader<'_>) -> Result<()> {
    let elem = r.read_i32()?;
    let n = count(r)?;
    if !(0..=4096).contains(&elem) {
        return Err(bad(r, format!("implausible bulk element size {elem}")));
    }
    r.skip(elem as u64 * n as u64)
}

/// Skip an `FUntypedBulkData` (header + inline payload unless stored
/// elsewhere or unused).
fn skip_bulk_data(r: &mut PkgReader<'_>) -> Result<()> {
    let flags = r.read_u32()?;
    let _count = r.read_i32()?;
    let size = r.read_i32()?;
    let _offset = r.read_i32()?;
    if flags & (0x01 | 0x20) == 0 {
        r.skip(size.max(0) as u64)?;
    }
    Ok(())
}

fn bad(r: &PkgReader<'_>, message: String) -> ParseError {
    ParseError::InvalidData {
        offset: r.pos(),
        message,
    }
}

fn unpack_normal(data: u32) -> [f32; 3] {
    [0, 8, 16].map(|s| ((data >> s) & 0xFF) as f32 / 127.5 - 1.0)
}

fn half(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((h >> 10) & 0x1F) as i32;
    let frac = (h & 0x3FF) as f32;
    match exp {
        0 => sign * frac * 2f32.powi(-24),
        31 => sign * f32::INFINITY,
        _ => sign * (1.0 + frac / 1024.0) * 2f32.powi(exp - 15),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::{BinaryWriter, Endianness};
    use crate::package::{
        EngineGeneration, NameTableEntry, ObjectRef, PackageHeader, PACKAGE_FILE_TAG,
    };

    #[test]
    fn parses_ut3_xbox360_v514_big_endian_without_section_f30() {
        let mut w = BinaryWriter::with_endianness(Endianness::Big);
        w.write_i32(0); // NetIndex
        w.write_i32(0); // "None" terminator (index)
        w.write_i32(0); // "None" terminator (number)
        w.write_bytes(&[0u8; 28]); // Bounds: FBoxSphereBounds
        w.write_i32(0); // BodySetup (null)
                        // kDOPNodes: elem_size=0, count=0
        w.write_i32(0);
        w.write_i32(0);
        // kDOPTriangles: elem_size=8, count=0
        w.write_i32(8);
        w.write_i32(0);
        w.write_i32(16); // InternalVersion (< 17 -> no name array)
        w.write_i32(1); // LOD count = 1

        // LOD 0: FUntypedBulkData (unused -> skip payload)
        w.write_u32(0x20);
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(0);

        // Sections: count = 1 (v514 UT3 Xbox 360 omits f30)
        w.write_i32(1);
        w.write_i32(0); // material
        w.write_i32(0); // f10
        w.write_i32(0); // f14
        w.write_i32(1); // shadow
        w.write_i32(0); // first_index
        w.write_i32(1); // num_faces
        w.write_i32(0); // first_vertex
        w.write_i32(2); // last_vertex
        w.write_i32(0); // index

        // Vertex stream: 3 positions
        w.write_i32(12); // vertex_size
        w.write_i32(3); // num_verts
        w.write_i32(12); // elem size
        w.write_i32(3); // bulk count
        for p in [[0.0f32, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]] {
            w.write_f32(p[0]);
            w.write_f32(p[1]);
            w.write_f32(p[2]);
        }

        // UV stream: 1 set, full precision, 24 bytes per item (8 normals + 4 color + 8 uv)
        w.write_i32(1); // num_uv
        w.write_i32(20); // item_size
        w.write_i32(3); // uv_verts
        w.write_i32(1); // full precision
        w.write_i32(20); // bulk elem size (8 + 4 + 8)
        w.write_i32(3); // bulk count
        for _ in 0..3 {
            w.write_u32(0); // tangent
            w.write_u32(0); // normal
            w.write_u32(0); // color
            w.write_f32(0.0);
            w.write_f32(0.0);
        }

        // Shadow volume stream (version < 686)
        w.write_i32(0); // item
        w.write_i32(0); // n
        w.write_i32(4); // bulk elem
        w.write_i32(0); // bulk count

        // Index stream: 3 u16 indices
        w.write_i32(3); // num_verts
        w.write_i32(2); // elem size
        w.write_i32(3); // bulk count
        w.write_u16(0);
        w.write_u16(1);
        w.write_u16(2);

        let data = w.into_bytes();
        let pkg = Package {
            header: PackageHeader {
                tag: PACKAGE_FILE_TAG,
                generation: EngineGeneration::Ue3,
                version: 514,
                licensee_version: 0,
                legacy_file_version: 0,
                file_version_ue4: 0,
                file_version_ue5: 0,
                total_header_size: 0,
                custom_versions: Vec::new(),
                folder_name: "None".into(),
                package_flags: 0,
                name_count: 1,
                name_offset: 0,
                export_count: 1,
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
            names: vec![NameTableEntry {
                name: "None".into(),
                ..Default::default()
            }],
            imports: Vec::new(),
            exports: vec![ExportEntry {
                class: ObjectRef::Null,
                super_field: ObjectRef::Null,
                archetype: ObjectRef::Null,
                outer: ObjectRef::Null,
                object_name: "SM_Xbox360".into(),
                flags: 0,
                serial_size: data.len() as i64,
                serial_offset: 0,
            }],
            reverse_bytes: true,
            source_dir: None,
        };

        let parsed = parse_static_mesh(&pkg, &pkg.exports[0], &data).unwrap();
        assert_eq!(parsed.mesh.vertices.len(), 3);
        assert_eq!(parsed.mesh.indices, vec![0, 1, 2]);
        assert_eq!(parsed.mesh.sections.len(), 1);
    }

    #[test]
    fn parses_udk_v868_static_mesh_with_compact_kdop_and_extra_header() {
        let mut w = BinaryWriter::with_endianness(Endianness::Little);
        w.write_i32(0); // NetIndex
        w.write_i32(0); // "None" terminator (index)
        w.write_i32(0); // "None" terminator (number)
        w.write_bytes(&[0u8; 28]); // Bounds: FBoxSphereBounds
        w.write_i32(0); // BodySetup (null)
        w.write_bytes(&[0u8; 24]); // FkDOPBounds RootBound (>= 770)
                                   // kDOPNodes: elem=0, count=0; kDOPTris: elem=8, count=0
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(8);
        w.write_i32(0);
        w.write_i32(18); // InternalVersion (>= 17, but >= 593 so no name array)
                         // v823+: unkFlag=0, TArray<FStaticMeshUnk5>(0), f74=1; v859+: unk=1
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(1);
        w.write_i32(1);
        w.write_i32(1); // LOD count = 1

        // LOD 0: FUntypedBulkData (unused)
        w.write_u32(0x20);
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(0);

        // Sections: count = 1 (with f30 count=0 + 1B has_ps3_data=0)
        w.write_i32(1);
        w.write_i32(0); // material
        w.write_i32(0); // f10
        w.write_i32(0); // f14
        w.write_i32(1); // bEnableShadowCasting
        w.write_i32(0); // first_index
        w.write_i32(1); // num_faces
        w.write_i32(0); // first_vertex
        w.write_i32(2); // last_vertex
        w.write_i32(0); // index
        w.write_i32(0); // f30 count = 0
        w.write_u8(0); // has_ps3_data = 0

        // Vertex stream: 3 FVectors
        w.write_i32(12);
        w.write_i32(3);
        w.write_i32(12);
        w.write_i32(3);
        for [x, y, z] in [[0.0f32, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]] {
            w.write_f32(x);
            w.write_f32(y);
            w.write_f32(z);
        }

        // UV stream: 1 set, half precision, 12B per item (8B normals + 4B UV)
        w.write_i32(1);
        w.write_i32(12);
        w.write_i32(3);
        w.write_i32(0); // full precision = false
        w.write_i32(12);
        w.write_i32(3);
        for _ in 0..3 {
            w.write_u32(0x7F7F_807F); // tangent
            w.write_u32(0xFF00_7F7F); // normal +Z
            w.write_u16(0);
            w.write_u16(0);
        }

        // Color stream (empty, >= 615): item_size=0, NumVerts=0
        w.write_i32(0);
        w.write_i32(0);
        // No ShadowVolumeStream (>= 686)

        // Indices: NumVerts=3, elem=2, count=3
        w.write_i32(3);
        w.write_i32(2);
        w.write_i32(3);
        w.write_u16(0);
        w.write_u16(1);
        w.write_u16(2);

        let data = w.into_bytes();
        let pkg = Package {
            header: PackageHeader {
                tag: PACKAGE_FILE_TAG,
                generation: EngineGeneration::Ue3,
                version: 868,
                licensee_version: 0,
                legacy_file_version: 0,
                file_version_ue4: 0,
                file_version_ue5: 0,
                total_header_size: 0,
                custom_versions: Vec::new(),
                folder_name: "None".into(),
                package_flags: 0,
                name_count: 1,
                name_offset: 0,
                export_count: 1,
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
            names: vec![NameTableEntry {
                name: "None".into(),
                ..Default::default()
            }],
            imports: Vec::new(),
            exports: vec![ExportEntry {
                class: ObjectRef::Null,
                super_field: ObjectRef::Null,
                archetype: ObjectRef::Null,
                outer: ObjectRef::Null,
                object_name: "SM_UDK868".into(),
                flags: 0,
                serial_size: data.len() as i64,
                serial_offset: 0,
            }],
            reverse_bytes: false,
            source_dir: None,
        };

        let parsed = parse_static_mesh(&pkg, &pkg.exports[0], &data).unwrap();
        assert_eq!(parsed.mesh.vertices.len(), 3);
        assert_eq!(parsed.mesh.indices, vec![0, 1, 2]);
        assert_eq!(parsed.mesh.sections.len(), 1);
    }

    fn build_synthetic_ue3_static_mesh(
        version: i32,
        unk_flag: i32,
        ps3_section_flag: u8,
        index_elem_size: i32,
    ) -> (Package, Vec<u8>) {
        build_with_sections(
            version,
            unk_flag,
            ps3_section_flag,
            index_elem_size,
            &[1],
            &[0, 1, 2],
        )
    }

    fn build_with_sections(
        version: i32,
        unk_flag: i32,
        ps3_section_flag: u8,
        index_elem_size: i32,
        sections: &[i32],
        indices: &[u32],
    ) -> (Package, Vec<u8>) {
        let mut w = BinaryWriter::new();
        w.write_i32(0); // NetIndex
        w.write_i32(0); // Property tag None (index 0)
        w.write_i32(0); // Property tag pad

        w.write_bytes(&[0u8; 28]); // Bounds: FBoxSphereBounds
        w.write_i32(0); // BodySetup
        if version >= 770 {
            w.write_bytes(&[0u8; 24]); // FkDOPBounds RootBound
        }
        w.write_i32(0);
        w.write_i32(0); // kDOPNodes
        w.write_i32(8);
        w.write_i32(0); // kDOPTriangles
        w.write_i32(18); // InternalVersion
        if version >= 823 {
            w.write_i32(unk_flag);
            w.write_i32(1); // 1 extra entry
            if version < 829 {
                w.write_i32(0); // 4-byte i32 entry
            } else {
                w.write_bytes(&[0u8; 7]); // 7-byte FStaticMeshUnk5
            }
            w.write_i32(1); // _f74
        }
        if version >= 859 {
            w.write_i32(1); // _unk859
        }
        w.write_i32(1); // LOD count = 1

        // FUntypedBulkData (unused)
        w.write_u32(0x20);
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(0);

        w.write_i32(sections.len() as i32);
        for &faces in sections {
            w.write_i32(0);
            w.write_i32(0);
            w.write_i32(0);
            if version >= 473 {
                w.write_i32(1);
            }
            w.write_i32(0);
            w.write_i32(faces);
            w.write_i32(0);
            w.write_i32(2);
            if version >= 492 {
                w.write_i32(0);
            }
            if version >= 514 {
                w.write_i32(0); // f30 count
            }
            if version >= 618 {
                w.write_u8(ps3_section_flag);
            }
        }

        // Vertices: 3 FVectors
        w.write_i32(12);
        w.write_i32(3);
        w.write_i32(12);
        w.write_i32(3);
        for [x, y, z] in [[0.0f32, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]] {
            w.write_f32(x);
            w.write_f32(y);
            w.write_f32(z);
        }

        // UV stream (12B items, half-precision)
        w.write_i32(1);
        w.write_i32(12);
        w.write_i32(3);
        w.write_i32(0);
        w.write_i32(12);
        w.write_i32(3);
        for _ in 0..3 {
            w.write_u32(0x7F7F_807F);
            w.write_u32(0xFF00_7F7F);
            w.write_u16(0);
            w.write_u16(0);
        }

        if version >= 615 {
            w.write_i32(0);
            w.write_i32(0);
        }
        if version < 686 {
            w.write_i32(0); // ShadowVolumeStream item
            w.write_i32(0); // ShadowVolumeStream n
            w.write_i32(0); // ShadowVolumeStream bulk elem
            w.write_i32(0); // ShadowVolumeStream bulk count
        }

        w.write_i32(3);
        w.write_i32(index_elem_size);
        w.write_i32(indices.len() as i32);
        for &idx in indices {
            if index_elem_size == 4 {
                w.write_u32(idx);
            } else {
                w.write_u16(idx as u16);
            }
        }

        let data = w.into_bytes();
        let pkg = Package {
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
                name_count: 1,
                name_offset: 0,
                export_count: 1,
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
            names: vec![NameTableEntry {
                name: "None".into(),
                ..Default::default()
            }],
            imports: Vec::new(),
            exports: vec![ExportEntry {
                class: ObjectRef::Null,
                super_field: ObjectRef::Null,
                archetype: ObjectRef::Null,
                outer: ObjectRef::Null,
                object_name: "SM_GateTest".into(),
                flags: 0,
                serial_size: data.len() as i64,
                serial_offset: 0,
            }],
            reverse_bytes: false,
            source_dir: None,
        };
        (pkg, data)
    }

    #[test]
    fn static_sections_only_keep_complete_triangles() {
        let (pkg, data) = build_with_sections(618, 0, 0, 2, &[2], &[0, 1, 2, 0]);
        let parsed = parse_static_mesh(&pkg, &pkg.exports[0], &data).unwrap();
        assert_eq!(parsed.mesh.indices, [0, 1, 2]);
        assert_eq!(parsed.mesh.sections[0].index_count, 3);
    }

    #[test]
    fn overlapping_static_sections_have_a_copy_limit() {
        let (pkg, data) = build_with_sections(618, 0, 0, 2, &[1; 5], &[0, 1, 2]);
        assert!(matches!(
            parse_static_mesh(&pkg, &pkg.exports[0], &data),
            Err(ParseError::InvalidData { .. })
        ));
    }

    #[test]
    fn box_hull_reads_w_first_and_applies_translation() {
        let matrix = [
            0.0f32, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 10.0, 20.0, 30.0,
        ];
        let values = [
            matrix
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect::<Vec<_>>(),
            2.0f32.to_le_bytes().to_vec(),
            4.0f32.to_le_bytes().to_vec(),
            6.0f32.to_le_bytes().to_vec(),
        ];
        let tags = ["TM", "X", "Y", "Z"]
            .into_iter()
            .zip(&values)
            .map(|(name, bytes)| {
                (
                    props::PropTag {
                        name: name.into(),
                        type_name: String::new(),
                        size: bytes.len() as i32,
                        array_index: 0,
                        bool_value: false,
                        struct_name: None,
                    },
                    bytes.as_slice(),
                )
            })
            .collect();
        let hull = box_hull(&tags, false).unwrap();
        assert_eq!(hull.vertices[0], [9.0, 18.0, 27.0]);
        assert_eq!(hull.vertices[7], [11.0, 22.0, 33.0]);
    }

    #[test]
    fn ue3_version_gates_cover_618_to_868_and_u32_indices() {
        for ver in [618, 770, 823, 829, 859] {
            let (pkg, data) = build_synthetic_ue3_static_mesh(ver, 0, 0, 4);
            let parsed = parse_static_mesh(&pkg, &pkg.exports[0], &data)
                .unwrap_or_else(|e| panic!("version {ver} failed: {e}"));
            assert_eq!(parsed.mesh.indices, vec![0, 1, 2]);
        }

        let (pkg_ps3, data_ps3) = build_synthetic_ue3_static_mesh(618, 0, 1, 2);
        assert!(matches!(
            parse_static_mesh(&pkg_ps3, &pkg_ps3.exports[0], &data_ps3),
            Err(ParseError::Unsupported(_))
        ));

        let (pkg_unk, data_unk) = build_synthetic_ue3_static_mesh(823, 1, 0, 2);
        assert!(matches!(
            parse_static_mesh(&pkg_unk, &pkg_unk.exports[0], &data_unk),
            Err(ParseError::Unsupported(_))
        ));
    }
}
