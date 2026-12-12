// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Earliest UE3: the Nov 2004 v469 source drop and the content shipped with
//! it (package versions 180..=194, licensee 0; `Header::is_early_ue3_proto`).
//! The package tables still look like UE2, so these packages are routed as
//! `EngineGeneration::Ue2`, but objects serialize the v469 way (engine source
//! `UnSkeletalMesh.h`, `UnTex.cpp`, `UnSkeletalAnim.h`, `GPackageFileVersion
//! = 186`): int32 array counts and names, UE2-style property tags (see
//! `props::read_tag`), and no `NetIndex`.
//!
//! This module holds the two native layouts that differ from later UE3:
//! `FStaticLODModel` (raw influences/wedges/faces/points next to the soft and
//! rigid render vertices) and `FStaticTexture2D` (plain `TLazyArray` mips).

use std::collections::HashMap;

use crate::assets::common::{export_reader, PkgReader};
use crate::codecs::texture;
use crate::error::{ParseError, Result};
use crate::ir::{IrInfluence, IrMeshSection, IrSkeletalMesh, IrTexture, IrTextureMip, IrVertex};
use crate::package::{ExportEntry, Package};

use super::props;

/// Bytes a single counted array may claim before it is rejected as corrupt.
fn count(r: &mut PkgReader<'_>, elem_bytes: usize) -> Result<usize> {
    let off = r.pos();
    let raw = r.read_i32()?;
    let n = usize::try_from(raw).ok().filter(|&n| {
        n.checked_mul(elem_bytes.max(1))
            .is_some_and(|b| b <= r.remaining())
    });
    n.ok_or_else(|| ParseError::InvalidData {
        offset: off,
        message: format!("early UE3 array count {raw} does not fit the export"),
    })
}

fn skip_array(r: &mut PkgReader<'_>, elem_bytes: usize) -> Result<()> {
    let n = count(r, elem_bytes)?;
    r.skip((n * elem_bytes) as u64)
}

/// `TLazyArray<T>`: an absolute end offset, then the `TArray`.
fn lazy_count(r: &mut PkgReader<'_>, elem_bytes: usize) -> Result<usize> {
    let _seek_pos = r.read_i32()?;
    count(r, elem_bytes)
}

/// Read every `FStaticLODModel` and build `mesh` geometry from LOD 0.
///
/// v469 `FStaticLODModel` order: Sections, IndexBuffer, SoftVertices,
/// RigidVertices, ShadowIndices, ActiveBoneIndices, ShadowTriangleDoubleSided,
/// Edges, then the raw `TLazyArray`s Influences, Wedges, Faces, Points. The
/// raw arrays carry every float weight with global bone indices (the data
/// the render streams are built from), so geometry comes from them.
pub(super) fn read_lod_models(r: &mut PkgReader<'_>, mesh: &mut IrSkeletalMesh) -> Result<()> {
    let lods = count(r, 1)?;
    if lods == 0 {
        return Ok(());
    }
    // FSkelMeshSection: 9 x u16 (TotalWedges is not serialized) + TArray<u16>.
    let sections = count(r, 22)?;
    for _ in 0..sections {
        r.skip(18)?;
        skip_array(r, 2)?;
    }
    skip_array(r, 2)?; // FRawIndexBuffer::Indices
    let _index_size = r.read_u32()?;
    skip_array(r, 40)?; // FSoftSkinVertex
    skip_array(r, 33)?; // FRigidSkinVertex
    skip_array(r, 2)?; // ShadowIndices
    skip_array(r, 2)?; // ActiveBoneIndices
    skip_array(r, 1)?; // ShadowTriangleDoubleSided
    skip_array(r, 16)?; // FMeshEdge

    // FVertInfluence: Weight, VertIndex, BoneIndex.
    let n = lazy_count(r, 8)?;
    let mut influences = Vec::with_capacity(n);
    for _ in 0..n {
        influences.push((r.read_f32()?, r.read_u16()?, r.read_u16()?));
    }
    // FMeshWedge: iVertex, U, V.
    let n = lazy_count(r, 10)?;
    let mut wedges = Vec::with_capacity(n);
    for _ in 0..n {
        wedges.push((r.read_u16()?, r.read_f32()?, r.read_f32()?));
    }
    // FMeshFace: iWedge[3], MeshMaterialIndex.
    let n = lazy_count(r, 8)?;
    let mut faces = Vec::with_capacity(n);
    for _ in 0..n {
        let w = [r.read_u16()?, r.read_u16()?, r.read_u16()?];
        faces.push((w, r.read_u16()?));
    }
    let n = lazy_count(r, 12)?;
    let mut points = Vec::with_capacity(n);
    for _ in 0..n {
        let v = r.read_fvector()?;
        points.push([v.x, v.y, v.z]);
    }
    if faces.is_empty() || points.is_empty() {
        return Err(ParseError::Unsupported(
            "early UE3 SkeletalMesh without raw LOD geometry".into(),
        ));
    }

    let mut per_point: Vec<Vec<IrInfluence>> = vec![Vec::new(); points.len()];
    for &(weight, point, bone) in &influences {
        if let Some(list) = per_point.get_mut(point as usize) {
            list.push(IrInfluence {
                bone: bone as u32,
                weight,
            });
        }
    }
    for list in &mut per_point {
        list.sort_by(|a, b| b.weight.total_cmp(&a.weight));
        list.truncate(8);
    }
    for &(point, u, v) in &wedges {
        let p = points.get(point as usize).copied().unwrap_or_default();
        let mut vertex = IrVertex::new(p, [u, v]);
        vertex.influences = per_point.get(point as usize).cloned().unwrap_or_default();
        mesh.add_vertex(vertex);
    }

    let mut by_material: HashMap<u16, Vec<u32>> = HashMap::new();
    let mut order = Vec::new();
    for &(w, mat) in &faces {
        if w.iter().any(|&i| i as usize >= wedges.len()) {
            continue;
        }
        by_material
            .entry(mat)
            .or_insert_with(|| {
                order.push(mat);
                Vec::new()
            })
            .extend(w.map(u32::from));
    }
    for mat in order {
        let run = by_material.remove(&mat).unwrap_or_default();
        mesh.sections.push(IrMeshSection {
            material_index: mat as i32,
            first_index: mesh.indices.len() as u32,
            index_count: run.len() as u32,
        });
        mesh.indices.extend(run);
    }
    // Later LODs are not read; the export ends after LODModels.
    Ok(())
}

/// v469 `UTexture2D`: property tags, `UTexture::SourceArt` (`TLazyArray<BYTE>`),
/// then `FStaticTexture2D`: SizeX, SizeY, Format (`EPixelFormat` as int32),
/// NumMips, and per mip `TLazyArray<BYTE>` Data, SizeX, SizeY.
pub fn read_texture2d(pkg: &Package, export: &ExportEntry, data: &[u8]) -> Result<IrTexture> {
    let mut r = export_reader(pkg, export, data)?;
    while let Some(tag) = props::read_tag(&mut r, pkg)? {
        props::skip_value(&mut r, &tag)?;
    }
    let n = lazy_count(&mut r, 1)?; // SourceArt
    r.skip(n as u64)?;
    let _size_x = r.read_u32()?;
    let _size_y = r.read_u32()?;
    let format_id = r.read_i32()?;
    let format = u8::try_from(format_id)
        .ok()
        .and_then(super::texture::format_from_ordinal)
        .ok_or(ParseError::UnsupportedCompression {
            codec: "early UE3 EPixelFormat",
        })?;
    let mips = count(&mut r, 12)?;
    let mut out = IrTexture::new(export.object_name.clone());
    for _ in 0..mips {
        let len = lazy_count(&mut r, 1)?;
        let bytes = r.read_bytes(len)?.to_vec();
        let (w, h) = (r.read_u32()?, r.read_u32()?);
        if bytes.is_empty() || w == 0 || h == 0 {
            continue;
        }
        if bytes.len() != super::texture::expected_mip_bytes(format, w, h) {
            return Err(ParseError::InvalidData {
                offset: r.pos(),
                message: format!("mip {w}x{h} has {} bytes", bytes.len()),
            });
        }
        let rgba = texture::decode(format, &bytes, w, h)?;
        out.push_mip(IrTextureMip::new(w, h, rgba)?)?;
    }
    if out.mips.is_empty() {
        return Err(ParseError::InvalidData {
            offset: r.pos(),
            message: "texture has no mip levels".into(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::{EngineGeneration, NameTableEntry, PackageHeader, PACKAGE_FILE_TAG};

    fn v180_pkg() -> Package {
        Package {
            header: PackageHeader {
                tag: PACKAGE_FILE_TAG,
                generation: EngineGeneration::Ue2,
                version: 180,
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
            names: ["None", "NumFrames", "bFlag", "Things"]
                .iter()
                .map(|s| NameTableEntry {
                    name: (*s).into(),
                    ..Default::default()
                })
                .collect(),
            imports: Vec::new(),
            exports: Vec::new(),
            reverse_bytes: false,
            source_dir: None,
        }
    }

    fn i32s(out: &mut Vec<u8>, v: &[i32]) {
        v.iter().for_each(|x| out.extend(x.to_le_bytes()));
    }

    #[test]
    fn v180_reads_ue2_style_property_tags() {
        let pkg = v180_pkg();
        assert!(pkg.header.is_early_ue3_proto());
        let mut b = Vec::new();
        i32s(&mut b, &[1]); // NumFrames: IntProperty, 4 bytes
        b.push(0x22);
        i32s(&mut b, &[30]);
        i32s(&mut b, &[2]); // bFlag: BoolProperty, value in bit 7
        b.push(0x83);
        i32s(&mut b, &[3]); // Things[2]: ArrayProperty, byte size, array index
        b.extend([0xD9, 8, 2]);
        i32s(&mut b, &[1, 7]);
        i32s(&mut b, &[0]); // None
        let mut r = PkgReader::new(&b, &pkg);
        let t = props::read_tag(&mut r, &pkg).unwrap().unwrap();
        assert_eq!(
            (t.name.as_str(), t.type_name.as_str(), t.size),
            ("NumFrames", "IntProperty", 4)
        );
        assert_eq!(props::read_i32_value(&mut r, &t).unwrap(), 30);
        let t = props::read_tag(&mut r, &pkg).unwrap().unwrap();
        assert!(t.is_type("BoolProperty") && t.bool_value);
        let t = props::read_tag(&mut r, &pkg).unwrap().unwrap();
        assert_eq!(
            (t.type_name.as_str(), t.size, t.array_index),
            ("ArrayProperty", 8, 2)
        );
        assert_eq!(props::read_obj_array(&mut r, &t).unwrap(), vec![7]);
        assert!(props::read_tag(&mut r, &pkg).unwrap().is_none());
    }

    #[test]
    fn v180_lod_model_builds_geometry_from_raw_arrays() {
        let pkg = v180_pkg();
        let mut b = Vec::new();
        i32s(&mut b, &[1, 0, 0]); // 1 LOD, 0 sections, 0 indices
        i32s(&mut b, &[3]); // IndexBuffer.Size
        i32s(&mut b, &[0, 0, 0, 0, 0, 0]); // soft, rigid, shadow, active, double-sided, edges
        i32s(&mut b, &[0, 2]); // Influences
        for (w, p, bone) in [(0.75f32, 0u16, 1u16), (0.25, 0, 0)] {
            b.extend(w.to_le_bytes());
            b.extend(p.to_le_bytes());
            b.extend(bone.to_le_bytes());
        }
        i32s(&mut b, &[0, 3]); // Wedges
        for p in 0u16..3 {
            b.extend(p.to_le_bytes());
            b.extend(0.5f32.to_le_bytes());
            b.extend(0.25f32.to_le_bytes());
        }
        i32s(&mut b, &[0, 1]); // Faces
        for v in [0u16, 1, 2, 4] {
            b.extend(v.to_le_bytes());
        }
        i32s(&mut b, &[0, 3]); // Points
        for v in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            b.extend(v.to_le_bytes());
        }
        let mut r = PkgReader::new(&b, &pkg);
        let mut mesh = IrSkeletalMesh::new("m".to_string());
        read_lod_models(&mut r, &mut mesh).unwrap();
        assert_eq!(r.remaining(), 0);
        assert_eq!(mesh.vertices.len(), 3);
        assert_eq!(mesh.indices, vec![0, 1, 2]);
        assert_eq!(mesh.sections[0].material_index, 4);
        let inf = &mesh.vertices[0].influences;
        assert_eq!((inf[0].bone, inf[0].weight), (1, 0.75));
        assert_eq!(mesh.vertices[1].position, [1.0, 0.0, 0.0]);
    }
}
