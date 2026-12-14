// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Integration tests for M2.3:
//! - R1.3: Nanite-only UE5 StaticMeshes (`Nanite::FResources`, UE5.0–5.3
//!   bitstream + `FUVRange_Old`, UE5.4+ `LMHStreamReader` + `FUVRange`,
//!   root + `.ubulk` streamable pages, cross-page vertex refs, fast + slow
//!   material tables, missing `.ubulk` & OOM/corrupt guards).
//! - R1.5: Uncooked UE4/UE5 StaticMeshes (`FRawMesh` v0/v1, UE4.24–4.27
//!   inline `FMeshDescription` with holed `TBitArray`, UE5.6+
//!   `StaticMeshDescriptionBulkData` + `FPackageTrailer` + deduplicated
//!   `FName` table, and cached editor `RenderData`).

use std::io::Write as _;
use std::sync::Mutex;

use unrealizer_core::assets::common::export_class_name;
use unrealizer_core::assets::ue45::static_mesh::read_static_mesh;
use unrealizer_core::assets::ue45::usmap::set_default_path;
use unrealizer_core::binary::BinaryWriter;
use unrealizer_core::error::ParseError;
use unrealizer_core::export::fbx::{export_mesh_as, FbxFormat};
use unrealizer_core::export::gltf::export_mesh as export_gltf_mesh;
use unrealizer_core::ir::IrSkeletalMesh;
use unrealizer_core::package::primitives::{write_fstring_fixed, FGuid};
use unrealizer_core::package::ue_version::{set_default, ue};
use unrealizer_core::package::{
    CustomVersion, EngineGeneration, ExportEntry, ImportEntry, NameTableEntry, ObjectRef, Package,
    PackageHeader, PACKAGE_FILE_TAG,
};

static UE_VER_LOCK: Mutex<()> = Mutex::new(());

const EDITOR_GUID: FGuid = FGuid {
    a: 0xE4B0_68ED,
    b: 0xF494_42E9,
    c: 0xA231_DA0B,
    d: 0x2E46_BB41,
};
const RENDER_GUID: FGuid = FGuid {
    a: 0x12F8_8B9F,
    b: 0x8875_4AFC,
    c: 0xA67C_D90C,
    d: 0x383A_BD29,
};
const RELEASE_GUID: FGuid = FGuid {
    a: 0x9C54_D522,
    b: 0xA826_4FBE,
    c: 0x9421_0746,
    d: 0x61B4_82D0,
};
const ENTERPRISE_GUID: FGuid = FGuid {
    a: 0x9DFF_BCD6,
    b: 0x494F_0158,
    c: 0xE221_1282,
    d: 0x3C92_A888,
};
const FORTNITE_GUID: FGuid = FGuid {
    a: 0x601D_1886,
    b: 0xAC64_4F84,
    c: 0xAA16_D3DE,
    d: 0x0DEA_C7D6,
};
const UE5_MAIN_GUID: FGuid = FGuid {
    a: 0x697D_D581,
    b: 0xE64F_41AB,
    c: 0xAA4A_51EC,
    d: 0xBEB7_B628,
};

fn cv(key: FGuid, version: i32) -> CustomVersion {
    CustomVersion { key, version }
}

fn write_fname(w: &mut BinaryWriter, idx: i32) {
    w.write_i32(idx);
    w.write_i32(0);
}

fn f32_to_f16_bits(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    let frac = (bits >> 13) & 0x3FF;
    if val == 0.0 {
        return sign;
    }
    if exp <= 0 {
        return sign;
    }
    if exp >= 31 {
        return sign | 0x7C00;
    }
    sign | ((exp as u16) << 10) | (frac as u16)
}

fn encode_zigzag(v: i32) -> u32 {
    ((v << 1) ^ (v >> 31)) as u32
}

fn encode_uv_float_zero() -> i32 {
    1 << 19
}

fn encode_uv_float_one() -> i32 {
    (1 << 19) + (1 << 14)
}

fn assert_valid_static_mesh(mesh: &IrSkeletalMesh, label: &str) {
    assert!(!mesh.vertices.is_empty(), "{label}: empty vertices");
    assert!(!mesh.indices.is_empty(), "{label}: empty indices");
    assert_eq!(mesh.indices.len() % 3, 0, "{label}: non-tri indices");
    assert!(!mesh.sections.is_empty(), "{label}: empty sections");
    let vlen = mesh.vertices.len();
    assert!(
        mesh.indices.iter().all(|&i| (i as usize) < vlen),
        "{label}: index out of bounds"
    );
    for (vi, v) in mesh.vertices.iter().enumerate() {
        assert!(
            v.position.iter().all(|c| c.is_finite()),
            "{label}: non-finite position at {vi}"
        );
        assert!(
            v.normal.iter().all(|c| c.is_finite()),
            "{label}: non-finite normal at {vi}"
        );
        assert!(
            v.uv.iter().all(|c| c.is_finite()),
            "{label}: non-finite uv at {vi}"
        );
        let nlen =
            (v.normal[0] * v.normal[0] + v.normal[1] * v.normal[1] + v.normal[2] * v.normal[2])
                .sqrt();
        assert!(
            (nlen - 1.0).abs() < 0.05,
            "{label}: non-unit normal {:?} (len={nlen}) at {vi}",
            v.normal
        );
    }
    for s in &mesh.sections {
        assert!(s.index_count > 0, "{label}: zero-index section");
        assert!(
            (s.first_index as usize) + (s.index_count as usize) <= mesh.indices.len(),
            "{label}: section out of bounds"
        );
        assert!(
            s.material_index >= 0 && (s.material_index as usize) < mesh.materials.len(),
            "{label}: section material_index {} >= materials len {}",
            s.material_index,
            mesh.materials.len()
        );
    }
    // Verify glTF 2.0 and Binary FBX export succeed cleanly on the decoded mesh.
    let gltf_doc = export_gltf_mesh(mesh, "mesh.bin")
        .unwrap_or_else(|e| panic!("{label}: gltf export failed: {e}"));
    assert!(
        gltf_doc.json.contains("\"POSITION\"") && !gltf_doc.bin.is_empty(),
        "{label}: invalid glTF output"
    );
    let fbx_bin = export_mesh_as(mesh, FbxFormat::Binary)
        .unwrap_or_else(|e| panic!("{label}: fbx export failed: {e}"));
    assert!(
        fbx_bin.starts_with(b"Kaydara FBX Binary  \0"),
        "{label}: invalid binary FBX header"
    );
}

fn make_pkg(
    ue4: i32,
    ue5: i32,
    package_flags: u32,
    names: Vec<&str>,
    custom_versions: Vec<CustomVersion>,
    export_names: Vec<(&str, i32)>,
) -> Package {
    let exports: Vec<ExportEntry> = export_names
        .into_iter()
        .map(|(obj_name, class_idx)| ExportEntry {
            class: ObjectRef::from_raw(class_idx),
            super_field: ObjectRef::Null,
            archetype: ObjectRef::Null,
            outer: ObjectRef::Null,
            object_name: obj_name.to_string(),
            flags: 0,
            serial_size: 0,
            serial_offset: 0,
        })
        .collect();
    let imports = vec![
        ImportEntry {
            class_package: "/Script/CoreUObject".into(),
            class_name: "Class".into(),
            outer: ObjectRef::Null,
            object_name: "StaticMesh".into(),
        },
        ImportEntry {
            class_package: "/Script/CoreUObject".into(),
            class_name: "Class".into(),
            outer: ObjectRef::Null,
            object_name: "StaticMeshDescriptionBulkData".into(),
        },
        ImportEntry {
            class_package: "/Script/Engine".into(),
            class_name: "Material".into(),
            outer: ObjectRef::Null,
            object_name: "M_TestMat0".into(),
        },
        ImportEntry {
            class_package: "/Script/Engine".into(),
            class_name: "Material".into(),
            outer: ObjectRef::Null,
            object_name: "M_TestMat1".into(),
        },
    ];
    Package {
        header: PackageHeader {
            tag: PACKAGE_FILE_TAG,
            generation: if ue5 > 0 {
                EngineGeneration::Ue5
            } else {
                EngineGeneration::Ue4
            },
            legacy_file_version: if ue5 >= 1016 {
                -9
            } else if ue5 > 0 {
                -8
            } else {
                -7
            },
            version: if ue5 > 0 { ue5 } else { ue4 },
            licensee_version: 0,
            file_version_ue4: ue4,
            file_version_ue5: ue5,
            custom_versions,
            package_flags,
            total_header_size: 0,
            folder_name: "/Game/Test".into(),
            name_count: names.len() as i32,
            name_offset: 0,
            export_count: exports.len() as i32,
            export_offset: 0,
            import_count: imports.len() as i32,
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
        names: names
            .into_iter()
            .map(|n| NameTableEntry {
                name: n.to_string(),
                flags: 0,
                non_case_preserving_hash: 0,
                case_preserving_hash: 0,
            })
            .collect(),
        imports,
        exports,
        reverse_bytes: false,
        source_dir: None,
    }
}

fn write_tagged_ue54_prop_static_materials(
    w: &mut BinaryWriter,
    indices: [i32; 7],
    mat_refs: &[i32],
) {
    let [idx_static_materials, idx_array_prop, idx_struct_prop, idx_static_material, idx_mat_iface, idx_obj_prop, idx_none] =
        indices;
    let mut val = BinaryWriter::new();
    val.write_i32(mat_refs.len() as i32);
    for &mref in mat_refs {
        // MaterialInterface ObjectProperty (ue5 >= 1012 type tree)
        write_fname(&mut val, idx_mat_iface);
        write_fname(&mut val, idx_obj_prop);
        val.write_i32(0); // inner_count = 0
        val.write_i32(4); // size = 4
        val.write_u8(0); // flags = 0
        val.write_i32(mref);
        write_fname(&mut val, idx_none);
    }
    let val_bytes = val.into_bytes();

    write_fname(w, idx_static_materials);
    // TypeTree: ArrayProperty(1) -> StructProperty(1) -> StaticMaterial(0)
    write_fname(w, idx_array_prop);
    w.write_i32(1);
    write_fname(w, idx_struct_prop);
    w.write_i32(1);
    write_fname(w, idx_static_material);
    w.write_i32(0);
    w.write_i32(val_bytes.len() as i32);
    w.write_u8(0); // flags = 0
    w.write_bytes(&val_bytes);
}

#[derive(Clone, Copy)]
struct SynthLmhClusterSpec<'a> {
    verts: &'a [([i32; 3], [f32; 2])],
    ref_verts: &'a [(usize, u8, u8)], // (local_vert_idx, page_cluster_idx, src_coded_vert)
    page_cluster_map: &'a [u32],      // (parent_page_idx << 8) | src_cluster_idx
    tris: &'a [([u32; 3], u8)],       // (local_tri_indices, mat_idx)
    edge_length: f32,
    use_slow_materials: bool,
}

/// Builds a UE5.4+ Nanite page (`FFixupChunk` + `FPageDiskHeader` +
/// `FClusterDiskHeader[]` + `FPageGPUHeader` + SOA `FPackedCluster[]` +
/// optional slow material table + `UVRanges` + `StripBitmask` + `IndexData` +
/// `PageClusterMap` + `VertexRefBitmask` + `VertexRefs` + `LMH` streams).
fn build_synth_nanite_page_54(clusters: &[SynthLmhClusterSpec<'_>], is_ue56_plus: bool) -> Vec<u8> {
    let mut w = BinaryWriter::new();
    let num_clusters = clusters.len();

    // 1. FFixupChunk (UE5.4..5.6)
    w.write_u16(0x464E);
    w.write_u16(num_clusters as u16);
    w.write_u16(0); // NumHierarchyFixups
    w.write_u16(0); // NumClusterFixups

    let page_disk_hdr_off = w.position() as usize;
    // FPageDiskHeader (UE5.4..5.6: 24 bytes)
    let pdh_pos = w.position();
    w.write_u32(num_clusters as u32);
    w.write_u32(0); // NumRawFloat4s
    w.write_u32(0); // NumVertexRefs (patched)
    w.write_u32(0); // DecodeInfoOffset
    w.write_u32(0); // StripBitmaskOffset (patched)
    w.write_u32(0); // VertexRefBitmaskOffset (patched)

    // FClusterDiskHeader[num_clusters] (UE5.4..5.6: 36 bytes each)
    let cdh_pos = w.position();
    for _ in 0..num_clusters {
        w.write_bytes(&[0u8; 36]);
    }

    // FPageGPUHeader (16 bytes)
    let gpu_page_hdr_off = w.position() as usize;
    w.write_u32(num_clusters as u32);
    w.write_u32(0);
    w.write_u32(0);
    w.write_u32(0);

    // SOA FPackedCluster[num_clusters]: 8 rows of 16 bytes each (UE5.5+)
    let num_rows = 8usize;
    let cluster_origin = w.position() as usize;
    w.write_bytes(&vec![0u8; num_clusters * num_rows * 16]);

    // Material table (for slow path clusters)
    let mut mat_encodings = vec![0u32; num_clusters];
    for (ci, spec) in clusters.iter().enumerate() {
        if spec.use_slow_materials {
            let mat_table_dwords = (w.position() as usize - gpu_page_hdr_off) / 4;
            // Group consecutive triangles with identical mat_idx
            let mut ranges: Vec<(usize, usize, u8)> = Vec::new();
            for (ti, &(_, mat)) in spec.tris.iter().enumerate() {
                if let Some(last) = ranges.last_mut() {
                    if last.2 == mat {
                        last.1 += 1;
                        continue;
                    }
                }
                ranges.push((ti, 1, mat));
            }
            for &(start, len, mat) in &ranges {
                let packed = (start as u32) | ((len as u32) << 8) | (((mat as u32) & 0x3F) << 16);
                w.write_u32(packed);
            }
            let enc = 0xFE00_0000u32
                | ((mat_table_dwords as u32) & 0x7_FFFF)
                | ((((ranges.len() - 1) as u32) & 0x3F) << 19);
            mat_encodings[ci] = enc;
        } else {
            let m0 = spec.tris.first().map_or(0, |t| t.1) as u32;
            let mut l0 = 0u32;
            let mut m1 = m0;
            let mut l1 = 0u32;
            let mut m2 = m0;
            for &(_, mat) in spec.tris {
                if mat as u32 == m0 && l1 == 0 {
                    l0 += 1;
                } else if l1 == 0 {
                    m1 = mat as u32;
                    l1 = 1;
                } else if mat as u32 == m1 && m2 == m0 {
                    l1 += 1;
                } else {
                    m2 = mat as u32;
                }
            }
            let enc = (m0 & 0x3F)
                | ((m1 & 0x3F) << 6)
                | ((m2 & 0x3F) << 12)
                | (((l0.saturating_sub(1)) & 0x7F) << 18)
                | ((l1 & 0x7F) << 25);
            mat_encodings[ci] = enc;
        }
    }

    // UVRanges (1 UV channel per cluster = 8 bytes each, FUVRange)
    let mut decode_info_offsets = vec![0u32; num_clusters];
    for (ci, _spec) in clusters.iter().enumerate() {
        decode_info_offsets[ci] = (w.position() as usize - gpu_page_hdr_off) as u32;
        // Min = 1<<19 (0.0), NumBits = 16 -> encoded 0 -> 0.0, encoded 1<<14 -> 1.0
        let min_zero = 1i32 << 19;
        let packed = ((min_zero as u32) << 5) | 16u32;
        w.write_u32(packed);
        w.write_u32(packed);
    }

    // StripBitmaskOffset (4 dwords * 12 bytes = 48 bytes per cluster)
    let strip_bitmask_offset = (w.position() as usize - page_disk_hdr_off) as u32;
    let mut index_data_offsets = vec![0u32; num_clusters];

    for (ci, spec) in clusters.iter().enumerate() {
        let mut s_mask = 0u32;
        let mut l_mask = 0u32;
        let mut w_mask = 0u32;
        let mut num_new = 0i32;
        let mut idx_bits = Vec::<u32>::new();
        for (ti, &(tri, _)) in spec.tris.iter().enumerate() {
            s_mask |= 1u32 << ti;
            if ti == 0 && tri == [0, 1, 2] {
                num_new += 3;
            } else if tri[2] as i32 == num_new {
                // 2 refs + 1 new (minus_num_ref = -2 -> l=1, w=0)
                l_mask |= 1u32 << ti;
                let base = num_new - 1;
                idx_bits.push((base - tri[0] as i32) as u32 & 31);
                idx_bits.push((base - tri[1] as i32) as u32 & 31);
                num_new += 1;
            } else {
                // 3 refs (minus_num_ref = -3 -> l=1, w=1)
                l_mask |= 1u32 << ti;
                w_mask |= 1u32 << ti;
                let base = num_new - 1;
                idx_bits.push((base - tri[0] as i32) as u32 & 31);
                idx_bits.push((base - tri[1] as i32) as u32 & 31);
                idx_bits.push((base - tri[2] as i32) as u32 & 31);
            }
        }
        let sb_off = page_disk_hdr_off + strip_bitmask_offset as usize + ci * 48;
        // Extend for this cluster's 48 bytes
        while w.position() as usize <= sb_off + 48 {
            w.write_u8(0);
        }
        w.patch_bytes(sb_off as u64, &s_mask.to_le_bytes());
        w.patch_bytes((sb_off + 4) as u64, &l_mask.to_le_bytes());
        w.patch_bytes((sb_off + 8) as u64, &w_mask.to_le_bytes());

        // Pack idx_bits (5 bits each)
        index_data_offsets[ci] = (w.position() as usize - page_disk_hdr_off) as u32;
        let total_bits = idx_bits.len() * 5;
        let total_bytes = total_bits.div_ceil(8).max(4);
        let mut buf = vec![0u8; total_bytes];
        for (bi, &val) in idx_bits.iter().enumerate() {
            let bit_pos = bi * 5;
            let byte_pos = bit_pos >> 3;
            let shift = bit_pos & 7;
            let cur = u16::from_le_bytes([buf[byte_pos], *buf.get(byte_pos + 1).unwrap_or(&0)]);
            let next = cur | (((val as u16) & 31) << shift);
            let le = next.to_le_bytes();
            buf[byte_pos] = le[0];
            if byte_pos + 1 < buf.len() {
                buf[byte_pos + 1] = le[1];
            }
        }
        w.write_bytes(&buf);
        while !(w.position() as usize - page_disk_hdr_off).is_multiple_of(4) {
            w.write_u8(0);
        }
    }

    // PageClusterMap
    let mut pcm_offsets = vec![0u32; num_clusters];
    for (ci, spec) in clusters.iter().enumerate() {
        pcm_offsets[ci] = (w.position() as usize - page_disk_hdr_off) as u32;
        for &entry in spec.page_cluster_map {
            w.write_u32(entry);
        }
    }

    // VertexRefBitmask (32 bytes per cluster)
    let vertex_ref_bitmask_offset = (w.position() as usize - page_disk_hdr_off) as u32;
    for spec in clusters {
        let mut mask = [0u32; 8];
        for &(vidx, _, _) in spec.ref_verts {
            mask[vidx >> 5] |= 1u32 << (vidx & 31);
        }
        for word in mask {
            w.write_u32(word);
        }
    }

    // VertexRefData: PageClusterIndex bytes across all clusters, then ZigZag-delta SrcCodedVertexIndex bytes
    let total_page_refs: usize = clusters.iter().map(|c| c.ref_verts.len()).sum();
    let mut ref_data_offsets = vec![0u32; num_clusters];
    let mut high_bytes = Vec::new();
    for (ci, spec) in clusters.iter().enumerate() {
        ref_data_offsets[ci] = (w.position() as usize - page_disk_hdr_off) as u32;
        let mut prev_src = 0i32;
        for &(_, pci, src_vert) in spec.ref_verts {
            w.write_u8(pci);
            let delta = (src_vert as i32) - prev_src;
            prev_src = src_vert as i32;
            high_bytes.push(encode_zigzag(delta) as u8);
        }
    }
    w.write_bytes(&high_bytes);
    while !(w.position() as usize - page_disk_hdr_off).is_multiple_of(4) {
        w.write_u8(0);
    }

    // LMH streams per cluster
    let mut lmh_offsets = vec![[0u32; 3]; num_clusters];
    for (ci, spec) in clusters.iter().enumerate() {
        let ref_set: std::collections::HashSet<usize> =
            spec.ref_verts.iter().map(|&(v, _, _)| v).collect();
        let non_refs: Vec<usize> = (0..spec.verts.len())
            .filter(|v| !ref_set.contains(v))
            .collect();

        // Low/Mid/High planes: we use PosBits = 16 -> 2 bytes per component (Low + Mid),
        // NormalPrecision = 9 -> 2 bytes per component (Low + Mid),
        // UV NumBits = 16 -> 2 bytes per component (Low + Mid).
        let mut low = Vec::new();
        let mut mid = Vec::new();
        let high = Vec::new();

        // 1. Positions (3 comps, prev = [1<<15, 1<<15, 1<<15])
        let mut prev_pos = [1i32 << 15, 1i32 << 15, 1i32 << 15];
        for &vi in &non_refs {
            let p = spec.verts[vi].0;
            for k in 0..3 {
                let d = p[k].wrapping_sub(prev_pos[k]);
                prev_pos[k] = p[k];
                let zz = encode_zigzag(d);
                low.push((zz & 0xFF) as u8);
                mid.push(((zz >> 8) & 0xFF) as u8);
            }
        }
        // 2. Normals (2 comps, prev = [0, 0], packed=(255, 255) -> [0, 0, 1])
        let mut prev_norm = [0i32; 2];
        for _ in &non_refs {
            for prev in &mut prev_norm {
                let target = 255i32; // center of 9-bit (0..511) -> f0=0, f1=0 -> normal [0,0,1]
                let d = target.wrapping_sub(*prev);
                *prev = target;
                let zz = encode_zigzag(d);
                low.push((zz & 0xFF) as u8);
                mid.push(((zz >> 8) & 0xFF) as u8);
            }
        }
        // 3. UVs (2 comps, prev = [0, 0], encoded as u_enc - min_zero)
        let mut prev_uv = [0i32; 2];
        for &vi in &non_refs {
            let uv = spec.verts[vi].1;
            for k in 0..2 {
                let enc = if (uv[k] - 1.0).abs() < 1e-4 {
                    encode_uv_float_one() - encode_uv_float_zero()
                } else {
                    0
                };
                let d = enc.wrapping_sub(prev_uv[k]);
                prev_uv[k] = enc;
                let zz = encode_zigzag(d);
                low.push((zz & 0xFF) as u8);
                mid.push(((zz >> 8) & 0xFF) as u8);
            }
        }

        lmh_offsets[ci][0] = (w.position() as usize - page_disk_hdr_off) as u32;
        w.write_bytes(&low);
        lmh_offsets[ci][1] = (w.position() as usize - page_disk_hdr_off) as u32;
        w.write_bytes(&mid);
        lmh_offsets[ci][2] = (w.position() as usize - page_disk_hdr_off) as u32;
        w.write_bytes(&high);
    }

    // Patch FPageDiskHeader
    w.patch_bytes(pdh_pos + 8, &(total_page_refs as u32).to_le_bytes());
    w.patch_bytes(pdh_pos + 16, &strip_bitmask_offset.to_le_bytes());
    w.patch_bytes(pdh_pos + 20, &vertex_ref_bitmask_offset.to_le_bytes());

    // Patch FClusterDiskHeader[ci]
    for (ci, spec) in clusters.iter().enumerate() {
        let base = cdh_pos + ci as u64 * 36;
        w.patch_bytes(base, &index_data_offsets[ci].to_le_bytes());
        w.patch_bytes(base + 4, &pcm_offsets[ci].to_le_bytes());
        w.patch_bytes(base + 8, &ref_data_offsets[ci].to_le_bytes());
        w.patch_bytes(base + 12, &lmh_offsets[ci][0].to_le_bytes());
        w.patch_bytes(base + 16, &lmh_offsets[ci][1].to_le_bytes());
        w.patch_bytes(base + 20, &lmh_offsets[ci][2].to_le_bytes());
        w.patch_bytes(base + 24, &(spec.ref_verts.len() as u32).to_le_bytes());
    }

    // Patch SOA FCluster[ci]
    let stride = 16usize * num_clusters.saturating_sub(1);
    for (ci, spec) in clusters.iter().enumerate() {
        let row_off = |row: usize| (cluster_origin + 16 * ci + row * (16 + stride)) as u64;
        // Row 0
        let w0 = if is_ue56_plus {
            (spec.verts.len() as u32) & 0x3FFF
        } else {
            (spec.verts.len() as u32) & 0x1FF
        };
        let w1 = (spec.tris.len() as u32) & 0xFF;
        w.patch_bytes(row_off(0), &w0.to_le_bytes());
        w.patch_bytes(row_off(0) + 4, &w1.to_le_bytes());

        // Row 1: PosStart = [0,0,0], BitsPerIndex=5 (4), PosPrecision=0 (20), PosBits=[16,16,16], NormalPrecision=9
        let p_packed =
            4u32 | (20u32 << 3) | (16u32 << 9) | (16u32 << 14) | (16u32 << 19) | (9u32 << 24);
        w.patch_bytes(row_off(1) + 12, &p_packed.to_le_bytes());

        // Row 3: EdgeLength f16 at offset +14
        w.patch_bytes(
            row_off(3) + 14,
            &f32_to_f16_bits(spec.edge_length).to_le_bytes(),
        );

        // Row 5: DecodeInfoOffset + NumUVs=1 + MaterialEncoding
        let a1 =
            (decode_info_offsets[ci] & 0x3F_FFFF) | (1u32 << if is_ue56_plus { 24 } else { 23 });
        w.patch_bytes(row_off(5) + 4, &a1.to_le_bytes());
        w.patch_bytes(row_off(5) + 12, &mat_encodings[ci].to_le_bytes());
    }

    w.into_bytes()
}

fn write_nanite_static_mesh_ue54(
    root_page: &[u8],
    stream_page: Option<&[u8]>,
    page_deps: &[u32],
    cooked_out_fallback_lods: usize,
) -> (Package, Vec<u8>, Option<Vec<u8>>) {
    let names = vec![
        "None",
        "StaticMaterials",
        "ArrayProperty",
        "StructProperty",
        "StaticMaterial",
        "MaterialInterface",
        "ObjectProperty",
    ];
    let mut pkg = make_pkg(
        522,
        1012,
        0x8000_0000, // PKG_FilterEditorOnly
        names,
        vec![],
        vec![("SM_NaniteOnly", -1)],
    );

    let mut w = BinaryWriter::new();
    w.write_u8(0); // EClassSerializationControlExtension (ue5 >= 1011)
    write_tagged_ue54_prop_static_materials(&mut w, [1, 2, 3, 4, 5, 6, 0], &[-3, -4]);
    write_fname(&mut w, 0); // None terminator
    w.write_i32(0); // ObjectGuid (none)

    w.write_bytes(&[1, 0]); // FStripDataFlags (editor stripped)
    w.write_bool32(true); // bCooked
    w.write_i32(0); // BodySetup
    w.write_i32(0); // NavCollision
    w.write_bytes(&[0u8; 16]); // LightingGuid
    w.write_i32(0); // Sockets = 0

    // FStaticMeshRenderData::LODResources
    w.write_i32(cooked_out_fallback_lods as i32);
    for _ in 0..cooked_out_fallback_lods {
        w.write_bytes(&[2, 0]); // strip: AV stripped
        w.write_i32(0); // 0 sections
        w.write_f32(1.0); // MaxDeviation
        w.write_bool32(true); // bIsLODCookedOut
        w.write_bool32(true); // bInlined
    }
    w.write_u8(0); // NumInlinedLODs

    // Nanite::FResources
    w.write_bytes(&[0, 0]); // StripFlags (not stripped)
    w.write_u32(1); // ResourceFlags
    if let Some(sp) = stream_page {
        // StreamablePages FByteBulkData -> IN_SEPARATE_FILE (1 << 8)
        w.write_u32(1 << 8);
        w.write_i32(sp.len() as i32);
        w.write_u32(sp.len() as u32);
        w.write_i64(0);
    } else {
        // Empty unused bulk
        w.write_u32(1 << 5); // UNUSED
        w.write_i32(0);
        w.write_u32(0);
        w.write_i64(0);
    }

    // RootData
    w.write_i32(root_page.len() as i32);
    w.write_bytes(root_page);

    // PageStreamingStates
    let total_pages = if stream_page.is_some() { 2 } else { 1 };
    w.write_i32(total_pages);
    // Page 0 (root)
    w.write_u32(0);
    w.write_u32(root_page.len() as u32);
    w.write_u32(root_page.len() as u32);
    w.write_u32(0);
    w.write_u16(0);
    w.write_u8(0);
    w.write_u8(0);
    if let Some(sp) = stream_page {
        // Page 1 (streamable, depends on Page 0)
        w.write_u32(0);
        w.write_u32(sp.len() as u32);
        w.write_u32(sp.len() as u32);
        w.write_u32(0);
        w.write_u16(page_deps.len() as u16);
        w.write_u8(0);
        w.write_u8(0);
    }

    w.write_i32(0); // HierarchyNodes
    w.write_i32(0); // HierarchyRootOffsets
    w.write_i32(page_deps.len() as i32);
    for &d in page_deps {
        w.write_u32(d);
    }
    w.write_i32(0); // ImposterAtlas
    w.write_i32(1); // NumRootPages
    w.write_i32(0); // PositionPrecision
    w.write_i32(9); // NormalPrecision
    w.write_u32(2); // NumInputTriangles
    w.write_u32(4); // NumInputVertices
    w.write_u16(1); // NumInputMeshes
    w.write_u16(1); // NumInputTexCoords
    w.write_u32(2); // NumClusters

    let data = w.into_bytes();
    pkg.exports[0].serial_size = data.len() as i64;
    (pkg, data, stream_page.map(|s| s.to_vec()))
}

#[test]
fn nanite_only_ue54_decodes_root_plus_ubulk_cross_page_refs_and_material_tables() {
    let root_cluster = SynthLmhClusterSpec {
        verts: &[
            ([0, 0, 0], [0.0, 0.0]),
            ([100, 0, 0], [1.0, 0.0]),
            ([0, 100, 0], [0.0, 1.0]),
        ],
        ref_verts: &[],
        page_cluster_map: &[],
        tris: &[([0, 1, 2], 0)],
        edge_length: -1.0, // leaf cluster
        use_slow_materials: false,
    };
    let root_page = build_synth_nanite_page_54(&[root_cluster], false);

    // Streaming page has 2 clusters: cluster 0 is non-leaf (EdgeLength > 0, skipped),
    // cluster 1 is leaf (EdgeLength < 0) with 2 cross-page refs from page 0 + 1 local non-ref vertex,
    // and uses the slow MaterialTable path with 2 material slots (mat 0 and mat 1).
    let stream_non_leaf = SynthLmhClusterSpec {
        verts: &[
            ([0, 0, 0], [0.0, 0.0]),
            ([10, 0, 0], [1.0, 0.0]),
            ([0, 10, 0], [0.0, 1.0]),
        ],
        ref_verts: &[],
        page_cluster_map: &[],
        tris: &[([0, 1, 2], 0)],
        edge_length: 2.0, // NOT a leaf -> skipped
        use_slow_materials: false,
    };
    let stream_leaf = SynthLmhClusterSpec {
        verts: &[
            ([0, 0, 0], [0.0, 0.0]), // vert 0: ref -> page 0 cluster 0 vert 1 ([100,0,0])
            ([0, 0, 0], [0.0, 0.0]), // vert 1: ref -> page 0 cluster 0 vert 2 ([0,100,0])
            ([100, 100, 0], [1.0, 1.0]), // vert 2: non-ref
            ([50, 50, 50], [0.0, 1.0]), // vert 3: non-ref
        ],
        ref_verts: &[(0, 0, 1), (1, 0, 2)],
        page_cluster_map: &[1 << 8], // parent_page_index=1 -> PageDependencies[0]=0, src_cluster=0
        tris: &[([0, 1, 2], 0), ([0, 2, 3], 1)],
        edge_length: -2.0, // leaf cluster
        use_slow_materials: true,
    };
    let stream_page = build_synth_nanite_page_54(&[stream_non_leaf, stream_leaf], false);

    let (pkg, data, ubulk) = write_nanite_static_mesh_ue54(
        &root_page,
        Some(&stream_page),
        &[0], // PageDependencies[0] = page 0
        1,    // 1 cooked-out fallback LOD
    );

    // 1. With .ubulk: decodes both leaf clusters (3 verts + 4 verts = 7 verts, 3 tris = 9 indices, 2 material sections)
    let mesh = read_static_mesh(&pkg, &pkg.exports[0], &data, ubulk.as_deref()).unwrap();
    assert_eq!(mesh.vertices.len(), 7);
    assert_eq!(mesh.indices.len(), 9);
    assert_eq!(mesh.sections.len(), 2);
    assert_eq!(mesh.materials.len(), 2);
    assert_eq!(mesh.materials[0].texture_ref, -3);
    assert_eq!(mesh.materials[1].texture_ref, -4);
    // Check cross-page resolved ref vertices on cluster 1 (vertices 3 and 4)
    assert_eq!(mesh.vertices[3].position, [100.0, 0.0, 0.0]);
    assert_eq!(mesh.vertices[4].position, [0.0, 100.0, 0.0]);
    assert_eq!(mesh.vertices[5].position, [100.0, 100.0, 0.0]);
    assert_eq!(mesh.vertices[6].position, [50.0, 50.0, 50.0]);
    assert_valid_static_mesh(&mesh, "nanite_ue54_root_and_ubulk");

    // 2. Without .ubulk: returns clear Unsupported error mentioning .ubulk
    let err = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap_err();
    assert!(
        matches!(err, ParseError::Unsupported(ref m) if m.contains(".ubulk")),
        "unexpected error without .ubulk: {err:?}"
    );
}

#[test]
fn nanite_only_ue51_bitstream_and_uvrange_old_decodes_cleanly() {
    // Build a UE5.1 (ue5=1008) Nanite page using BitStreamReader + FUVRange_Old
    let mut pw = BinaryWriter::new();
    // FFixupChunk (UE5.0..5.2): NumClusters(u16), NumHier(u16), NumClusFix(u16), Pad(u16)
    pw.write_u16(1);
    pw.write_u16(0);
    pw.write_u16(0);
    pw.write_u16(0);

    let pdh_off = pw.position() as usize;
    let pdh_pos = pw.position();
    // FPageDiskHeader (< UE5.4): GpuSize, NumClusters, NumRawFloat4s, NumTexCoords, NumVertexRefs, DecodeInfoOff, StripBitmaskOff, VertexRefBitmaskOff
    pw.write_u32(0);
    pw.write_u32(1);
    pw.write_u32(0);
    pw.write_u32(1);
    pw.write_u32(0);
    pw.write_u32(0);
    pw.write_u32(0); // StripBitmaskOffset (patched)
    pw.write_u32(0); // VertexRefBitmaskOffset (patched)

    let cdh_pos = pw.position();
    // FClusterDiskHeader (< UE5.4): 32 bytes
    pw.write_bytes(&[0u8; 32]);

    let gpu_off = pw.position() as usize;
    // FPageGPUHeader (16B)
    pw.write_u32(1);
    pw.write_u32(0);
    pw.write_u32(0);
    pw.write_u32(0);

    // 1 cluster: 7 rows (Row 0..5 + Row 6 VertReuseBatchInfo) = 112 bytes
    let clus_off = pw.position();
    pw.write_bytes(&[0u8; 7 * 16]);

    // FUVRange_Old (32 bytes) at gpu_off
    let decode_info_off = (pw.position() as usize - gpu_off) as u32;
    pw.write_i32(0); // Min[0]
    pw.write_i32(0); // Min[1]
    pw.write_u32(100); // GapStart[0]
    pw.write_u32(100); // GapStart[1]
    pw.write_u32(0); // GapLength[0]
    pw.write_u32(0); // GapLength[1]
    pw.write_i32(0); // Precision = 0 -> scale = 1.0
    pw.write_u32(0); // Pad

    // StripBitmaskOffset: 1 start triangle [0, 1, 2] -> s=1, l=0, w=0
    let strip_off = (pw.position() as usize - pdh_off) as u32;
    pw.write_u32(1);
    pw.write_u32(0);
    pw.write_u32(0);
    pw.write_bytes(&[0u8; 36]);

    let idx_off = (pw.position() as usize - pdh_off) as u32;
    pw.write_u32(0);
    let pcm_off = (pw.position() as usize - pdh_off) as u32;
    let vrb_off = (pw.position() as usize - pdh_off) as u32;
    pw.write_bytes(&[0u8; 32]);
    let vrd_off = (pw.position() as usize - pdh_off) as u32;

    // Position bitstream: PosBits=[8,8,8] -> 24 bits = 3 bytes/vert
    let pos_off = (pw.position() as usize - pdh_off) as u32;
    pw.write_bytes(&[0, 0, 0]);
    pw.write_bytes(&[50, 0, 0]);
    pw.write_bytes(&[0, 50, 0]);

    // Attribute bitstream: NormalPrecision=9 -> 18 bits (value 255 | (255<<9)), UV=8+8 -> 16 bits -> 34 bits -> 5 bytes/vert
    let attr_off = (pw.position() as usize - pdh_off) as u32;
    let norm_bits: u64 = 255 | (255 << 9);
    for (u, v) in [(0u64, 0u64), (1, 0), (0, 1)] {
        let bits = norm_bits | (u << 18) | (v << 26);
        pw.write_bytes(&bits.to_le_bytes()[..5]);
    }

    pw.patch_bytes(pdh_pos + 24, &strip_off.to_le_bytes());
    pw.patch_bytes(pdh_pos + 28, &vrb_off.to_le_bytes());
    pw.patch_bytes(cdh_pos, &idx_off.to_le_bytes());
    pw.patch_bytes(cdh_pos + 4, &pcm_off.to_le_bytes());
    pw.patch_bytes(cdh_pos + 8, &vrd_off.to_le_bytes());
    pw.patch_bytes(cdh_pos + 12, &pos_off.to_le_bytes());
    pw.patch_bytes(cdh_pos + 16, &attr_off.to_le_bytes());

    // Patch Cluster
    pw.patch_bytes(clus_off, &3u32.to_le_bytes()); // NumVerts=3
    pw.patch_bytes(clus_off + 4, &1u32.to_le_bytes()); // NumTris=1
                                                       // Row 1 (< 5.4): BitsPerIndex=5, PosPrecision=0 (0+8=8 << 4), PosBits=[8,8,8], NormalPrecision=9 (not read in 5.1, uses 9)
    let p_packed = 5u32 | (8u32 << 4) | (8u32 << 9) | (8u32 << 14) | (8u32 << 19);
    pw.patch_bytes(clus_off + 16 + 12, &p_packed.to_le_bytes());
    // Row 3: EdgeLength = -1.0f16
    pw.patch_bytes(clus_off + 3 * 16 + 14, &f32_to_f16_bits(-1.0).to_le_bytes());
    // Row 5 (< 5.3): BitsPerAttribute=34, DecodeInfoOffset, NumUVs=1 (bit 22), UVBitOffsets = 0x88 (8 bits U, 8 bits V), MaterialEncoding=0
    pw.patch_bytes(clus_off + 5 * 16, &(34u32 << 22).to_le_bytes());
    let a1 = (decode_info_off & 0x3F_FFFF) | (1u32 << 22);
    pw.patch_bytes(clus_off + 5 * 16 + 4, &a1.to_le_bytes());
    pw.patch_bytes(clus_off + 5 * 16 + 8, &0x88u32.to_le_bytes());

    let root_page = pw.into_bytes();

    // Build UE5.1 StaticMesh package
    let mut pkg = make_pkg(
        522,
        1008,
        0x8000_0000,
        vec!["None"],
        vec![],
        vec![("SM_Nanite51", -1)],
    );
    let mut w = BinaryWriter::new();
    write_fname(&mut w, 0);
    w.write_i32(0); // ObjectGuid
    w.write_bytes(&[1, 0]);
    w.write_bool32(true);
    w.write_i32(0);
    w.write_i32(0);
    w.write_bytes(&[0u8; 16]);
    w.write_i32(0);
    w.write_i32(0); // LODResources.len = 0
    w.write_u8(0); // NumInlinedLODs
                   // Nanite::FResources
    w.write_bytes(&[0, 0]);
    w.write_u32(1);
    w.write_u32(1 << 5); // UNUSED StreamablePages
    w.write_i32(0);
    w.write_u32(0);
    w.write_i64(0);
    w.write_i32(root_page.len() as i32);
    w.write_bytes(&root_page);
    w.write_i32(1); // 1 PageStreamingState (UE5.1: 24 bytes)
    w.write_u32(0);
    w.write_u32(root_page.len() as u32);
    w.write_u32(root_page.len() as u32);
    w.write_u32(0);
    w.write_u32(0);
    w.write_u32(0);
    w.write_i32(0); // HierarchyNodes
    w.write_i32(0); // HierarchyRootOffsets
    w.write_i32(0); // PageDependencies
    w.write_i32(0); // ImposterAtlas
    w.write_i32(1); // NumRootPages
    w.write_i32(0);
    w.write_u32(1);
    w.write_u32(3);
    w.write_u16(1);
    w.write_u16(1);
    w.write_u32(1);

    let data = w.into_bytes();
    pkg.exports[0].serial_size = data.len() as i64;
    let mesh = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap();
    assert_eq!(mesh.vertices.len(), 3);
    assert_eq!(mesh.indices, vec![0, 1, 2]);
    assert_eq!(mesh.vertices[1].position, [50.0, 0.0, 0.0]);
    assert_eq!(mesh.vertices[2].position, [0.0, 50.0, 0.0]);
    assert_eq!(mesh.vertices[1].uv, [1.0, 0.0]);
    assert_valid_static_mesh(&mesh, "nanite_ue51_bitstream");
}

#[test]
fn nanite_corrupt_magic_and_oom_counts_fail_cleanly() {
    let mut bad_page = build_synth_nanite_page_54(
        &[SynthLmhClusterSpec {
            verts: &[
                ([0, 0, 0], [0.0, 0.0]),
                ([10, 0, 0], [1.0, 0.0]),
                ([0, 10, 0], [0.0, 1.0]),
            ],
            ref_verts: &[],
            page_cluster_map: &[],
            tris: &[([0, 1, 2], 0)],
            edge_length: -1.0,
            use_slow_materials: false,
        }],
        false,
    );
    // Corrupt FFixupChunk magic (0x464E -> 0xDEAD)
    bad_page[0] = 0xAD;
    bad_page[1] = 0xDE;
    let (pkg, data, _) = write_nanite_static_mesh_ue54(&bad_page, None, &[], 0);
    let err = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap_err();
    assert!(matches!(err, ParseError::InvalidData { .. }), "{err:?}");

    // Restore magic, corrupt FPageDiskHeader NumClusters to 999 (> 256)
    bad_page[0] = 0x4E;
    bad_page[1] = 0x46;
    bad_page[8..12].copy_from_slice(&999u32.to_le_bytes());
    let (pkg, data, _) = write_nanite_static_mesh_ue54(&bad_page, None, &[], 0);
    let err = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap_err();
    assert!(matches!(err, ParseError::InvalidData { .. }), "{err:?}");

    // Oversized pos_bits (25 > 24) in Cluster Row 1 must fail cleanly without LmhReader panic
    let mut bad_pos_bits_page = build_synth_nanite_page_54(
        &[SynthLmhClusterSpec {
            verts: &[
                ([0, 0, 0], [0.0, 0.0]),
                ([10, 0, 0], [1.0, 0.0]),
                ([0, 10, 0], [0.0, 1.0]),
            ],
            ref_verts: &[],
            page_cluster_map: &[],
            tris: &[([0, 1, 2], 0)],
            edge_length: -1.0,
            use_slow_materials: false,
        }],
        false,
    );
    // Cluster Row 1 + 12 (p_packed): 1-cluster page -> FFixup(8) + PDH(24) + CDH(36) + PGPU(16) + Row0(16) + 12 = 112
    let p_packed_off = 8 + 24 + 36 + 16 + 16 + 12;
    let bad_p_packed =
        4u32 | (20u32 << 3) | (25u32 << 9) | (16u32 << 14) | (16u32 << 19) | (9u32 << 24);
    bad_pos_bits_page[p_packed_off..p_packed_off + 4].copy_from_slice(&bad_p_packed.to_le_bytes());
    let (pkg, data, _) = write_nanite_static_mesh_ue54(&bad_pos_bits_page, None, &[], 0);
    let err = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap_err();
    assert!(matches!(err, ParseError::InvalidData { .. }), "{err:?}");
}

#[test]
fn nanite_strip_non_start_left_and_right_triangles_decode_exact_indices() {
    struct StripClusterSpec<'a> {
        verts: &'a [([i32; 3], [f32; 2])],
        s_mask: u32,
        l_mask: u32,
        w_mask: u32,
        idx_bits: &'a [u32],
        num_tris: usize,
    }

    // Build a UE5.4+ Nanite page with 2 leaf clusters exercising non-start strip triangles:
    // Cluster 0: Tri0 = Start(0-ref) [0,1,2]; Tri1 = Left non-start [1,3,2]; Tri2 = Right non-start [2,3,4].
    // Cluster 1: Tri0 = Start(0-ref) [0,1,2]; Tri1 = Right non-start [0,2,3]; Tri2 = Right non-start + 1 ref [0,3,1].
    let build_strip_cluster_page = |specs: &[StripClusterSpec<'_>]| -> Vec<u8> {
        let mut w = BinaryWriter::new();
        let num_clusters = specs.len();
        w.write_u16(0x464E);
        w.write_u16(num_clusters as u16);
        w.write_u16(0);
        w.write_u16(0);

        let pdh_off = w.position() as usize;
        let pdh_pos = w.position();
        w.write_u32(num_clusters as u32);
        w.write_u32(0);
        w.write_u32(0);
        w.write_u32(0);
        w.write_u32(0);
        w.write_u32(0);

        let cdh_pos = w.position();
        for _ in 0..num_clusters {
            w.write_bytes(&[0u8; 36]);
        }

        let gpu_off = w.position() as usize;
        w.write_u32(num_clusters as u32);
        w.write_u32(0);
        w.write_u32(0);
        w.write_u32(0);

        let cluster_origin = w.position() as usize;
        w.write_bytes(&vec![0u8; num_clusters * 8 * 16]);

        let mut decode_info_offsets = vec![0u32; num_clusters];
        for off in &mut decode_info_offsets {
            *off = (w.position() as usize - gpu_off) as u32;
            let packed = (((1i32 << 19) as u32) << 5) | 16u32;
            w.write_u32(packed);
            w.write_u32(packed);
        }

        let strip_bitmask_offset = (w.position() as usize - pdh_off) as u32;
        let mut index_data_offsets = vec![0u32; num_clusters];
        w.write_bytes(&vec![0u8; num_clusters * 48]);
        for (ci, spec) in specs.iter().enumerate() {
            let sb_off = pdh_off + strip_bitmask_offset as usize + ci * 48;
            w.patch_bytes(sb_off as u64, &spec.s_mask.to_le_bytes());
            w.patch_bytes((sb_off + 4) as u64, &spec.l_mask.to_le_bytes());
            w.patch_bytes((sb_off + 8) as u64, &spec.w_mask.to_le_bytes());

            index_data_offsets[ci] = (w.position() as usize - pdh_off) as u32;
            let total_bytes = (spec.idx_bits.len() * 5).div_ceil(8).max(4);
            let mut buf = vec![0u8; total_bytes];
            for (bi, &val) in spec.idx_bits.iter().enumerate() {
                let bit_pos = bi * 5;
                let byte_pos = bit_pos >> 3;
                let shift = bit_pos & 7;
                let cur = u16::from_le_bytes([buf[byte_pos], *buf.get(byte_pos + 1).unwrap_or(&0)]);
                let next = cur | (((val as u16) & 31) << shift);
                let le = next.to_le_bytes();
                buf[byte_pos] = le[0];
                if byte_pos + 1 < buf.len() {
                    buf[byte_pos + 1] = le[1];
                }
            }
            w.write_bytes(&buf);
            while !(w.position() as usize - pdh_off).is_multiple_of(4) {
                w.write_u8(0);
            }
        }

        let pcm_off = (w.position() as usize - pdh_off) as u32;
        let vrb_off = (w.position() as usize - pdh_off) as u32;
        w.write_bytes(&vec![0u8; num_clusters * 32]);
        let vrd_off = (w.position() as usize - pdh_off) as u32;

        let mut lmh_offsets = vec![[0u32; 3]; num_clusters];
        for (ci, spec) in specs.iter().enumerate() {
            let mut low = Vec::new();
            let mut mid = Vec::new();
            let mut prev_pos = [1i32 << 15; 3];
            for &(p, _) in spec.verts {
                for k in 0..3 {
                    let zz = encode_zigzag(p[k].wrapping_sub(prev_pos[k]));
                    prev_pos[k] = p[k];
                    low.push((zz & 0xFF) as u8);
                    mid.push(((zz >> 8) & 0xFF) as u8);
                }
            }
            let mut prev_norm = [0i32; 2];
            for _ in spec.verts {
                for prev in &mut prev_norm {
                    let zz = encode_zigzag(255i32.wrapping_sub(*prev));
                    *prev = 255;
                    low.push((zz & 0xFF) as u8);
                    mid.push(((zz >> 8) & 0xFF) as u8);
                }
            }
            let mut prev_uv = [0i32; 2];
            for &(_, uv) in spec.verts {
                for &u in &uv {
                    let enc = if (u - 1.0).abs() < 1e-4 {
                        encode_uv_float_one() - encode_uv_float_zero()
                    } else {
                        0
                    };
                    let zz = encode_zigzag(enc.wrapping_sub(prev_uv[0]));
                    prev_uv[0] = enc;
                    low.push((zz & 0xFF) as u8);
                    mid.push(((zz >> 8) & 0xFF) as u8);
                }
                prev_uv = [0, 0];
            }
            lmh_offsets[ci][0] = (w.position() as usize - pdh_off) as u32;
            w.write_bytes(&low);
            lmh_offsets[ci][1] = (w.position() as usize - pdh_off) as u32;
            w.write_bytes(&mid);
            lmh_offsets[ci][2] = (w.position() as usize - pdh_off) as u32;
        }

        w.patch_bytes(pdh_pos + 16, &strip_bitmask_offset.to_le_bytes());
        w.patch_bytes(pdh_pos + 20, &vrb_off.to_le_bytes());
        for ci in 0..num_clusters {
            let base = cdh_pos + ci as u64 * 36;
            w.patch_bytes(base, &index_data_offsets[ci].to_le_bytes());
            w.patch_bytes(base + 4, &pcm_off.to_le_bytes());
            w.patch_bytes(base + 8, &vrd_off.to_le_bytes());
            w.patch_bytes(base + 12, &lmh_offsets[ci][0].to_le_bytes());
            w.patch_bytes(base + 16, &lmh_offsets[ci][1].to_le_bytes());
            w.patch_bytes(base + 20, &lmh_offsets[ci][2].to_le_bytes());
        }

        let stride = 16usize * num_clusters.saturating_sub(1);
        for (ci, spec) in specs.iter().enumerate() {
            let row_off = |row: usize| (cluster_origin + 16 * ci + row * (16 + stride)) as u64;
            w.patch_bytes(row_off(0), &(spec.verts.len() as u32).to_le_bytes());
            w.patch_bytes(row_off(0) + 4, &(spec.num_tris as u32).to_le_bytes());
            let p_packed =
                4u32 | (20u32 << 3) | (16u32 << 9) | (16u32 << 14) | (16u32 << 19) | (9u32 << 24);
            w.patch_bytes(row_off(1) + 12, &p_packed.to_le_bytes());
            w.patch_bytes(row_off(3) + 14, &f32_to_f16_bits(-1.0).to_le_bytes());
            let a1 = (decode_info_offsets[ci] & 0x3F_FFFF) | (1u32 << 23);
            w.patch_bytes(row_off(5) + 4, &a1.to_le_bytes());
            // Fast material encoding: 1 range covering all num_tris at slot 0
            let mat_enc = ((spec.num_tris as u32 - 1) & 0x7F) << 18;
            w.patch_bytes(row_off(5) + 12, &mat_enc.to_le_bytes());
        }
        w.into_bytes()
    };

    let c0_verts = [
        ([0, 0, 0], [0.0, 0.0]),
        ([100, 0, 0], [1.0, 0.0]),
        ([0, 100, 0], [0.0, 1.0]),
        ([100, 100, 0], [1.0, 1.0]),
        ([50, 200, 0], [0.0, 1.0]),
    ];
    let c1_verts = [
        ([0, 0, 100], [0.0, 0.0]),
        ([100, 0, 100], [1.0, 0.0]),
        ([0, 100, 100], [0.0, 1.0]),
        ([-100, 100, 100], [1.0, 1.0]),
    ];
    let page = build_strip_cluster_page(&[
        // Tri0: s=1,l=0,w=0 -> [0,1,2]; Tri1: s=0,l=1,w=0 -> [1,3,2]; Tri2: s=0,l=0,w=0 -> [2,3,4]
        StripClusterSpec {
            verts: &c0_verts,
            s_mask: 0b001,
            l_mask: 0b010,
            w_mask: 0b000,
            idx_bits: &[],
            num_tris: 3,
        },
        // Tri0: s=1,l=0,w=0 -> [0,1,2]; Tri1: s=0,l=0,w=0 -> [0,2,3]; Tri2: s=0,l=0,w=1 (ref=1 via idx 2) -> [0,3,1]
        StripClusterSpec {
            verts: &c1_verts,
            s_mask: 0b001,
            l_mask: 0b000,
            w_mask: 0b100,
            idx_bits: &[2],
            num_tris: 3,
        },
    ]);
    let (pkg, data, _) = write_nanite_static_mesh_ue54(&page, None, &[], 0);
    let mesh = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap();
    assert_eq!(mesh.vertices.len(), 9);
    assert_eq!(
        mesh.indices,
        vec![
            0, 1, 2, 1, 3, 2, 2, 3, 4, // cluster 0: Start, Left non-start, Right non-start
            5, 6, 7, 5, 7, 8, 5, 8,
            6, // cluster 1: Start, Right non-start, Right non-start + ref
        ]
    );
    assert_valid_static_mesh(&mesh, "nanite_strip_non_start_left_and_right");
}

#[test]
fn nanite_reverse_page_dependency_order_resolves_chained_refs() {
    // Root Page 0 depends on Stream Page 1, which depends on Stream Page 2 (higher index!).
    // Chained refs: Page 0 -> Page 1 -> Page 2 must resolve in topological order [2, 1, 0].
    let page2 = build_synth_nanite_page_54(
        &[SynthLmhClusterSpec {
            verts: &[
                ([77, 88, 99], [0.0, 0.0]),
                ([10, 0, 0], [1.0, 0.0]),
                ([0, 10, 0], [0.0, 1.0]),
            ],
            ref_verts: &[],
            page_cluster_map: &[],
            tris: &[([0, 1, 2], 0)],
            edge_length: 2.0, // non-leaf, only supplies ref source
            use_slow_materials: false,
        }],
        false,
    );
    let page1 = build_synth_nanite_page_54(
        &[SynthLmhClusterSpec {
            verts: &[
                ([0, 0, 0], [0.0, 0.0]), // ref -> PageDependencies[0] = Page 2, vert 0
                ([20, 0, 0], [1.0, 0.0]),
                ([0, 20, 0], [0.0, 1.0]),
            ],
            ref_verts: &[(0, 0, 0)],
            page_cluster_map: &[1 << 8],
            tris: &[([0, 1, 2], 0)],
            edge_length: 2.0, // non-leaf, relays chained ref
            use_slow_materials: false,
        }],
        false,
    );
    let page0 = build_synth_nanite_page_54(
        &[SynthLmhClusterSpec {
            verts: &[
                ([0, 0, 0], [0.0, 0.0]), // ref -> PageDependencies[1] = Page 1, vert 0
                ([30, 0, 0], [1.0, 0.0]),
                ([0, 30, 0], [0.0, 1.0]),
            ],
            ref_verts: &[(0, 0, 0)],
            page_cluster_map: &[1 << 8],
            tris: &[([0, 1, 2], 0)],
            edge_length: -1.0, // leaf
            use_slow_materials: false,
        }],
        false,
    );

    let mut ubulk = Vec::new();
    let p1_off = ubulk.len() as u32;
    ubulk.extend_from_slice(&page1);
    let p2_off = ubulk.len() as u32;
    ubulk.extend_from_slice(&page2);

    let mut pkg = make_pkg(
        522,
        1012,
        0x8000_0000,
        vec!["None"],
        vec![],
        vec![("SM_Topo", -1)],
    );
    let mut w = BinaryWriter::new();
    w.write_u8(0);
    write_fname(&mut w, 0);
    w.write_i32(0);
    w.write_bytes(&[1, 0]);
    w.write_bool32(true);
    w.write_i32(0);
    w.write_i32(0);
    w.write_bytes(&[0u8; 16]);
    w.write_i32(0);
    w.write_i32(0);
    w.write_u8(0);
    w.write_bytes(&[0, 0]);
    w.write_u32(1);
    // StreamablePages in .ubulk
    w.write_u32(1 << 8);
    w.write_i32(ubulk.len() as i32);
    w.write_u32(ubulk.len() as u32);
    w.write_i64(0);
    w.write_i32(page0.len() as i32);
    w.write_bytes(&page0);
    // PageStreamingStates: 3 pages (0 -> dep 1, 1 -> dep 2, 2 -> none)
    w.write_i32(3);
    // Page 0: deps_start = 1, deps_num = 1
    w.write_u32(0);
    w.write_u32(page0.len() as u32);
    w.write_u32(page0.len() as u32);
    w.write_u32(1);
    w.write_u16(1);
    w.write_u8(0);
    w.write_u8(0);
    // Page 1: deps_start = 0, deps_num = 1
    w.write_u32(p1_off);
    w.write_u32(page1.len() as u32);
    w.write_u32(page1.len() as u32);
    w.write_u32(0);
    w.write_u16(1);
    w.write_u8(0);
    w.write_u8(0);
    // Page 2: no deps
    w.write_u32(p2_off);
    w.write_u32(page2.len() as u32);
    w.write_u32(page2.len() as u32);
    w.write_u32(0);
    w.write_u16(0);
    w.write_u8(0);
    w.write_u8(0);

    w.write_i32(0);
    w.write_i32(0);
    w.write_i32(2); // PageDependencies = [2, 1]
    w.write_u32(2);
    w.write_u32(1);
    w.write_i32(0);
    w.write_i32(1); // NumRootPages = 1
    w.write_i32(0);
    w.write_i32(9);
    w.write_u32(1);
    w.write_u32(3);
    w.write_u16(1);
    w.write_u16(1);
    w.write_u32(1);

    let data = w.into_bytes();
    pkg.exports[0].serial_size = data.len() as i64;
    let mesh = read_static_mesh(&pkg, &pkg.exports[0], &data, Some(&ubulk)).unwrap();
    assert_eq!(mesh.vertices[0].position, [77.0, 88.0, 99.0]);
    assert_valid_static_mesh(&mesh, "nanite_topo_reverse_deps");
}

fn build_raw_mesh_payload(version: i32) -> Vec<u8> {
    let mut w = BinaryWriter::new();
    w.write_i32(version);
    w.write_i32(0); // LicenseeVersion
                    // FaceMaterialIndices (2 faces)
    w.write_i32(2);
    w.write_i32(0);
    w.write_i32(1);
    // FaceSmoothingMasks
    w.write_i32(2);
    w.write_u32(1);
    w.write_u32(1);
    // VertexPositions (4 verts)
    w.write_i32(4);
    for p in [
        [0.0f32, 0.0, 0.0],
        [100.0, 0.0, 0.0],
        [100.0, 100.0, 0.0],
        [0.0, 100.0, 0.0],
    ] {
        w.write_f32(p[0]);
        w.write_f32(p[1]);
        w.write_f32(p[2]);
    }
    // WedgeIndices (6 wedges)
    w.write_i32(6);
    for idx in [0u32, 1, 2, 0, 2, 3] {
        w.write_u32(idx);
    }
    // WedgeTangentX, WedgeTangentY (empty)
    w.write_i32(0);
    w.write_i32(0);
    // WedgeTangentZ (empty on v0 to test smooth normal fallback, populated on v1)
    if version == 0 {
        w.write_i32(0);
    } else {
        w.write_i32(6);
        for _ in 0..6 {
            w.write_f32(0.0);
            w.write_f32(0.0);
            w.write_f32(1.0);
        }
    }
    // WedgeTexCoords[8]
    w.write_i32(6);
    for uv in [
        [0.0f32, 0.0],
        [1.0, 0.0],
        [1.0, 1.0],
        [0.0, 0.0],
        [1.0, 1.0],
        [0.0, 1.0],
    ] {
        w.write_f32(uv[0]);
        w.write_f32(uv[1]);
    }
    for _ in 1..8 {
        w.write_i32(0);
    }
    w.write_i32(0); // WedgeColors
    if version >= 1 {
        w.write_i32(2);
        w.write_i32(0);
        w.write_i32(1);
    }
    w.into_bytes()
}

fn wrap_zlib_bulk(payload: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(payload).unwrap();
    let comp = enc.finish().unwrap();
    let mut chunk = BinaryWriter::new();
    chunk.write_i64(PACKAGE_FILE_TAG as i64);
    chunk.write_i64(131_072);
    chunk.write_i64(comp.len() as i64);
    chunk.write_i64(payload.len() as i64);
    chunk.write_i64(comp.len() as i64);
    chunk.write_i64(payload.len() as i64);
    chunk.write_bytes(&comp);
    chunk.into_bytes()
}

#[test]
fn uncooked_frawmesh_v0_and_v1_zlib_with_section_info_map_decode() {
    for (version, compressed) in [(0, false), (1, true)] {
        let raw = build_raw_mesh_payload(version);
        let stored = if compressed {
            wrap_zlib_bulk(&raw)
        } else {
            raw.clone()
        };

        let names = vec![
            "None",
            "SourceModels",
            "ArrayProperty",
            "StructProperty",
            "StaticMeshSourceModel",
            "Materials",
            "ObjectProperty",
        ];
        let mut pkg = make_pkg(
            508, // UE4.14
            0,
            0, // editor package
            names,
            vec![cv(EDITOR_GUID, 9), cv(RENDER_GUID, 10), cv(RELEASE_GUID, 4)],
            vec![("SM_RawMeshTest", -1)],
        );

        let mut w = BinaryWriter::new();
        // Tagged props: SourceModels (1 element) + Materials (2 elements)
        let mut sm_val = BinaryWriter::new();
        sm_val.write_i32(1);
        write_fname(&mut sm_val, 1);
        write_fname(&mut sm_val, 3);
        sm_val.write_i32(8);
        sm_val.write_i32(0);
        write_fname(&mut sm_val, 4);
        sm_val.write_bytes(&[0u8; 16]);
        sm_val.write_u8(0);
        write_fname(&mut sm_val, 0); // None terminator for 1 struct element
        let sm_bytes = sm_val.into_bytes();
        write_fname(&mut w, 1);
        write_fname(&mut w, 2);
        w.write_i32(sm_bytes.len() as i32);
        w.write_i32(0);
        write_fname(&mut w, 3);
        w.write_u8(0);
        w.write_bytes(&sm_bytes);

        write_fname(&mut w, 0); // None
        w.write_i32(0); // ObjectGuid

        w.write_bytes(&[0, 0]); // editor NOT stripped
        w.write_bool32(false); // !bCooked
        w.write_i32(0); // BodySetup
        w.write_i32(0); // NavCollision
        write_fstring_fixed(&mut w, ""); // HighResSourceMeshName
        w.write_u32(0); // HighResSourceMeshCRC
        w.write_bytes(&[0u8; 16]); // LightingGuid
        w.write_i32(0); // Sockets = 0

        // FRawMeshBulkData: FByteBulkData (inline FORCE_INLINE = 1<<6 | optional ZLIB = 1<<1)
        let bulk_flags = (1u32 << 6) | if compressed { 1u32 << 1 } else { 0 };
        w.write_u32(bulk_flags);
        w.write_i32(raw.len() as i32);
        w.write_u32(stored.len() as u32);
        w.write_i64(0);
        w.write_bytes(&stored);
        w.write_bytes(&[0u8; 16]); // Guid
        w.write_bool32(false); // bGuidIsHash

        // Native SectionInfoMap (editor_ver=9 < 10 && release_ver=4 < 5): remap section 1 -> material slot 0, section 0 -> material slot 1
        w.write_i32(2);
        w.write_u32(0);
        w.write_i32(1);
        w.write_bool32(true);
        w.write_bool32(true);
        w.write_u32(1);
        w.write_i32(0);
        w.write_bool32(true);
        w.write_bool32(true);

        // Tail: bHasSpeedTreeWind=false + StaticMaterials[2]
        w.write_bool32(false);
        w.write_i32(2);
        for mref in [-3i32, -4] {
            w.write_i32(mref);
            write_fname(&mut w, 0); // MaterialSlotName
            write_fname(&mut w, 0); // ImportedMaterialSlotName
            w.write_bytes(&[0u8; 24]); // UVChannelData
        }

        let data = w.into_bytes();
        pkg.exports[0].serial_size = data.len() as i64;
        let mesh = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap();
        assert_eq!(mesh.vertices.len(), 6);
        assert_eq!(mesh.indices.len(), 6);
        assert_eq!(mesh.sections.len(), 2);
        assert_eq!(mesh.sections[0].material_index, 1);
        assert_eq!(mesh.sections[1].material_index, 0);
        assert_eq!(mesh.materials.len(), 2);
        assert_eq!(mesh.materials[0].texture_ref, -3);
        assert_eq!(mesh.materials[1].texture_ref, -4);
        assert_valid_static_mesh(&mesh, &format!("raw_mesh_v{version}_zlib_{compressed}"));
    }
}

fn write_bit_array(w: &mut BinaryWriter, num_bits: usize, set_bits: &[usize]) {
    w.write_i32(num_bits as i32);
    let words_len = num_bits.div_ceil(32);
    let mut words = vec![0u32; words_len];
    for &b in set_bits {
        words[b >> 5] |= 1u32 << (b & 31);
    }
    for word in words {
        w.write_u32(word);
    }
}

#[test]
fn uncooked_ue426_holed_mesh_description_decodes_cleanly() {
    // Build UE4.26 FMeshDescription legacy payload with a hole at element ID 1!
    let mut md = BinaryWriter::new();
    let valid_ids = [0usize, 2, 3]; // NumBits = 4, hole at 1

    // 1. VertexArray
    write_bit_array(&mut md, 4, &valid_ids);
    // 2. VertexInstanceArray
    write_bit_array(&mut md, 4, &valid_ids);
    for &vid in &valid_ids {
        md.write_i32(vid as i32);
    }
    // 3. EdgeArray (empty)
    write_bit_array(&mut md, 0, &[]);
    // 4. PolygonArray (1 polygon)
    write_bit_array(&mut md, 1, &[0]);
    md.write_i32(0); // VertexInstanceIDs empty
    md.write_i32(0); // PolygonGroupID = 0
                     // 5. PolygonGroupArray (1 group)
    write_bit_array(&mut md, 1, &[0]);

    // 6. 5 TAttributesSets (Vertex, VertexInstance, Edge, Polygon, PolygonGroup)
    // VertexAttributesSet: 4 elements, 1 attribute ("Position", FVector3f)
    md.write_i32(4);
    md.write_i32(1);
    write_fstring_fixed(&mut md, "Position");
    md.write_u32(1); // FVector3f
    md.write_i32(4); // EntryNumElements
    md.write_i32(1); // NumChannels
    md.write_i32(12); // BulkSerialize ElementSize
    md.write_i32(4); // BulkSerialize Count (dense over 4 slots including hole at 1!)
    for p in [
        [0.0f32, 0.0, 0.0],
        [999.0, 999.0, 999.0], // hole slot 1 (must be ignored!)
        [100.0, 0.0, 0.0],
        [0.0, 100.0, 0.0],
    ] {
        md.write_f32(p[0]);
        md.write_f32(p[1]);
        md.write_f32(p[2]);
    }
    md.write_bytes(&[0u8; 12]); // DefaultValue
    md.write_u32(0); // Flags

    // VertexInstanceAttributesSet: 4 elements, 2 attributes ("Normal", "TextureCoordinate")
    md.write_i32(4);
    md.write_i32(2);
    write_fstring_fixed(&mut md, "Normal");
    md.write_u32(1);
    md.write_i32(4);
    md.write_i32(1);
    md.write_i32(12);
    md.write_i32(4);
    for _ in 0..4 {
        md.write_f32(0.0);
        md.write_f32(0.0);
        md.write_f32(1.0);
    }
    md.write_bytes(&[0u8; 12]);
    md.write_u32(0);

    write_fstring_fixed(&mut md, "TextureCoordinate");
    md.write_u32(2); // FVector2f
    md.write_i32(4);
    md.write_i32(1);
    md.write_i32(8);
    md.write_i32(4);
    for uv in [[0.0f32, 0.0], [0.0, 0.0], [1.0, 0.0], [0.0, 1.0]] {
        md.write_f32(uv[0]);
        md.write_f32(uv[1]);
    }
    md.write_bytes(&[0u8; 8]);
    md.write_u32(0);

    // EdgeAttributesSet, PolygonAttributesSet (empty)
    for _ in 0..2 {
        md.write_i32(0);
        md.write_i32(0);
    }
    // PolygonGroupAttributesSet: 1 element, 1 attribute ("ImportedMaterialSlotName", FName)
    md.write_i32(1);
    md.write_i32(1);
    write_fstring_fixed(&mut md, "ImportedMaterialSlotName");
    md.write_u32(6); // FName
    md.write_i32(1);
    md.write_i32(1);
    md.write_i32(1); // TArray<FName> len=1
    write_fstring_fixed(&mut md, "SlotA");
    write_fstring_fixed(&mut md, "None");
    md.write_u32(0);

    // 7. TriangleArray + TriangleAttributesSet (MeshDescriptionTriangles = 35)
    write_bit_array(&mut md, 1, &[0]);
    md.write_i32(0);
    md.write_i32(2);
    md.write_i32(3);
    md.write_i32(0); // PolygonID
    md.write_i32(1);
    md.write_i32(0);

    let md_bytes = md.into_bytes();

    // Build UE4.26 StaticMesh package with inline FMeshDescriptionBulkData
    let names = vec![
        "None",
        "SourceModels",
        "ArrayProperty",
        "StructProperty",
        "StaticMeshSourceModel",
        "SlotA",
    ];
    let mut pkg = make_pkg(
        519,
        0,
        0,
        names,
        vec![
            cv(EDITOR_GUID, 38),
            cv(RENDER_GUID, 44),
            cv(RELEASE_GUID, 29),
            cv(ENTERPRISE_GUID, 8),
        ],
        vec![("SM_UE426MeshDesc", -1)],
    );

    let mut w = BinaryWriter::new();
    let mut sm_val = BinaryWriter::new();
    sm_val.write_i32(1);
    write_fname(&mut sm_val, 1);
    write_fname(&mut sm_val, 3);
    sm_val.write_i32(8);
    sm_val.write_i32(0);
    write_fname(&mut sm_val, 4);
    sm_val.write_bytes(&[0u8; 16]);
    sm_val.write_u8(0);
    write_fname(&mut sm_val, 0); // None terminator for 1 struct element
    let sm_bytes = sm_val.into_bytes();
    write_fname(&mut w, 1);
    write_fname(&mut w, 2);
    w.write_i32(sm_bytes.len() as i32);
    w.write_i32(0);
    write_fname(&mut w, 3);
    w.write_u8(0);
    w.write_bytes(&sm_bytes);
    write_fname(&mut w, 0);
    w.write_i32(0); // ObjectGuid

    w.write_bytes(&[0, 0]);
    w.write_bool32(false);
    w.write_i32(0);
    w.write_i32(0);
    write_fstring_fixed(&mut w, "");
    w.write_u32(0);
    w.write_bytes(&[0u8; 16]);
    w.write_i32(0);

    // Inline bIsValid = true + FMeshDescriptionBulkData
    w.write_bool32(true);
    w.write_u32(1 << 6); // FORCE_INLINE
    w.write_i32(md_bytes.len() as i32);
    w.write_u32(md_bytes.len() as u32);
    w.write_i64(0);
    w.write_bytes(&md_bytes);
    w.write_bytes(&[0u8; 16]); // Guid
    w.write_bool32(false); // bGuidIsHash

    w.write_bool32(false); // bHasSpeedTreeWind
    w.write_i32(1); // StaticMaterials[1]
    w.write_i32(-3);
    write_fname(&mut w, 5);
    write_fname(&mut w, 5);
    w.write_bytes(&[0u8; 24]);

    let data = w.into_bytes();
    pkg.exports[0].serial_size = data.len() as i64;
    let mesh = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap();
    assert_eq!(mesh.vertices.len(), 3);
    assert_eq!(mesh.indices, vec![0, 1, 2]);
    assert!(
        mesh.vertices.iter().all(|v| v.position[0] < 500.0),
        "hole vertex leaked into output!"
    );
    assert_eq!(mesh.materials[0].texture_ref, -3);
    assert_valid_static_mesh(&mesh, "ue426_holed_mesh_description");
}

#[test]
fn uncooked_ue56_mesh_description_package_trailer_and_dedup_fnames_decode() {
    // Build UE5.6+ FMeshDescription payload (new Elements map + DynamicMeshAttributesTriangleLabels=257 deduplicated FNames)
    let mut md = BinaryWriter::new();
    md.write_i32(4); // 4 ElementTypes

    // 1. Vertices
    write_fstring_fixed(&mut md, "Vertices");
    md.write_i32(1);
    write_bit_array(&mut md, 3, &[0, 1, 2]);
    md.write_i32(0); // NumHoles
    md.write_i32(3); // NumElements
    md.write_i32(1); // AttributeCount
    write_fstring_fixed(&mut md, "Position");
    md.write_u32(1); // FVector3f
    md.write_u32(1); // Extent
    md.write_i32(3);
    md.write_i32(1);
    md.write_u32(1); // ChannelExtent
    md.write_i32(12);
    md.write_i32(3);
    for p in [[0.0f32, 0.0, 0.0], [100.0, 0.0, 0.0], [0.0, 100.0, 0.0]] {
        md.write_f32(p[0]);
        md.write_f32(p[1]);
        md.write_f32(p[2]);
    }
    md.write_bytes(&[0u8; 12]);
    md.write_u32(0);

    // 2. VertexInstances
    write_fstring_fixed(&mut md, "VertexInstances");
    md.write_i32(1);
    write_bit_array(&mut md, 3, &[0, 1, 2]);
    md.write_i32(0);
    md.write_i32(3);
    md.write_i32(2); // VertexIndex, TextureCoordinate
    write_fstring_fixed(&mut md, "VertexIndex");
    md.write_u32(4); // i32
    md.write_u32(1);
    md.write_i32(3);
    md.write_i32(1);
    md.write_u32(1);
    md.write_i32(4);
    md.write_i32(3);
    for i in [0i32, 1, 2] {
        md.write_i32(i);
    }
    md.write_i32(-1);
    md.write_u32(0);

    write_fstring_fixed(&mut md, "TextureCoordinate");
    md.write_u32(2); // FVector2f
    md.write_u32(1);
    md.write_i32(3);
    md.write_i32(1);
    md.write_u32(1);
    md.write_i32(8);
    md.write_i32(3);
    for uv in [[0.0f32, 0.0], [1.0, 0.0], [0.0, 1.0]] {
        md.write_f32(uv[0]);
        md.write_f32(uv[1]);
    }
    md.write_bytes(&[0u8; 8]);
    md.write_u32(0);

    // 3. Triangles
    write_fstring_fixed(&mut md, "Triangles");
    md.write_i32(1);
    write_bit_array(&mut md, 1, &[0]);
    md.write_i32(0);
    md.write_i32(1);
    md.write_i32(2); // VertexInstanceIndex, PolygonGroupIndex
    write_fstring_fixed(&mut md, "VertexInstanceIndex");
    md.write_u32(4);
    md.write_u32(3); // Extent=3!
    md.write_i32(1);
    md.write_i32(1);
    md.write_u32(3);
    md.write_i32(4);
    md.write_i32(3);
    md.write_i32(0);
    md.write_i32(1);
    md.write_i32(2);
    md.write_i32(-1);
    md.write_u32(0);

    write_fstring_fixed(&mut md, "PolygonGroupIndex");
    md.write_u32(4);
    md.write_u32(1);
    md.write_i32(1);
    md.write_i32(1);
    md.write_u32(1);
    md.write_i32(4);
    md.write_i32(1);
    md.write_i32(0);
    md.write_i32(0);
    md.write_u32(0);

    // 4. PolygonGroups with UE5.6+ deduplicated FName table (NumNames=3, NumUniqueNames=2 -> U8 index table!)
    write_fstring_fixed(&mut md, "PolygonGroups");
    md.write_i32(1);
    write_bit_array(&mut md, 3, &[0, 1, 2]);
    md.write_i32(0);
    md.write_i32(3);
    md.write_i32(1);
    write_fstring_fixed(&mut md, "ImportedMaterialSlotName");
    md.write_u32(6); // FName
    md.write_u32(1);
    md.write_i32(3);
    md.write_i32(1);
    md.write_u32(1);
    // Deduplicated FName array (fortnite_ver >= 257):
    md.write_u32(3); // NumNames = 3
    md.write_u32(2); // NumUniqueNames = 2
    write_fstring_fixed(&mut md, "SlotHero");
    write_fstring_fixed(&mut md, "SlotTrim");
    md.write_u8(0); // EIndexSize::U8
    md.write_u8(0); // pg 0 -> "SlotHero"
    md.write_u8(1); // pg 1 -> "SlotTrim"
    md.write_u8(0); // pg 2 -> "SlotHero"
    write_fstring_fixed(&mut md, "None");
    md.write_u32(0);

    let md_bytes = md.into_bytes();

    // Build FCompressedBuffer (method=0 uncompressed)
    let mut cbuf = BinaryWriter::new();
    let total_comp_size = (64 + md_bytes.len()) as u64;
    cbuf.write_bytes(&0xB775_6362u32.to_be_bytes());
    cbuf.write_bytes(&[0u8; 4]);
    cbuf.write_u8(0); // method = 0 (None)
    cbuf.write_bytes(&[0u8; 3]);
    cbuf.write_u32(0);
    cbuf.write_bytes(&(md_bytes.len() as u64).to_be_bytes());
    cbuf.write_bytes(&total_comp_size.to_be_bytes());
    cbuf.write_bytes(&[0u8; 32]);
    cbuf.write_bytes(&md_bytes);
    let cbuf_bytes = cbuf.into_bytes();

    let payload_id = [0x42u8; 20];

    let names = vec![
        "None",
        "SourceModels",
        "ArrayProperty",
        "StructProperty",
        "StaticMeshSourceModel",
        "StaticMeshDescriptionBulkData",
        "ObjectProperty",
        "SlotTrim",
        "SlotHero",
    ];
    let mut pkg = make_pkg(
        522,
        1018,
        0,
        names,
        vec![
            cv(EDITOR_GUID, 40),
            cv(RENDER_GUID, 49),
            cv(ENTERPRISE_GUID, 8),
            cv(UE5_MAIN_GUID, 127),
            cv(FORTNITE_GUID, 273),
        ],
        vec![
            ("SM_UE56MeshDesc", -1),
            ("StaticMeshDescriptionBulkData_0", -2),
        ],
    );

    let mut w = BinaryWriter::new();
    // Export 0: StaticMesh
    w.write_u8(0); // EClassSerializationControlExtension
                   // UE5.4+ (ue5 >= 1012) PropertyTag for SourceModels:
                   // Name("SourceModels"), TypeTree: ArrayProperty(1) -> StructProperty(1) -> StaticMeshSourceModel(0)
    write_fname(&mut w, 1);
    write_fname(&mut w, 2);
    w.write_i32(1);
    write_fname(&mut w, 3);
    w.write_i32(1);
    write_fname(&mut w, 4);
    w.write_i32(0);
    let mut arr_val = BinaryWriter::new();
    arr_val.write_i32(1); // 1 source model
                          // Struct entry: StaticMeshDescriptionBulkData ObjectProperty -> export 2 (1-based)
    write_fname(&mut arr_val, 5);
    write_fname(&mut arr_val, 6);
    arr_val.write_i32(0);
    arr_val.write_i32(4);
    arr_val.write_u8(0);
    arr_val.write_i32(2); // Export index 1 -> 1-based ref 2!
    write_fname(&mut arr_val, 0); // None
    let arr_bytes = arr_val.into_bytes();
    w.write_i32(arr_bytes.len() as i32);
    w.write_u8(0); // flags
    w.write_bytes(&arr_bytes);
    write_fname(&mut w, 0); // None
    w.write_i32(0); // ObjectGuid

    w.write_bytes(&[0, 0]);
    w.write_bool32(false);
    w.write_i32(0); // BodySetup
    w.write_i32(0); // NavCollision
    w.write_bytes(&[0u8; 16]); // LightingGuid
    w.write_i32(0); // Sockets
    w.write_bool32(false); // bHasSpeedTreeWind
                           // StaticMaterials[2]: slot 0 is "SlotTrim", slot 1 is "SlotHero" (tests ImportedMaterialSlotName remapping!)
    w.write_i32(2);
    w.write_i32(-3);
    write_fname(&mut w, 7);
    write_fname(&mut w, 7);
    w.write_bytes(&[0u8; 24]);
    w.write_i32(0); // OverlayMaterialInterface
    w.write_i32(-4);
    write_fname(&mut w, 8);
    write_fname(&mut w, 8);
    w.write_bytes(&[0u8; 24]);
    w.write_i32(0);

    pkg.exports[0].serial_size = w.position() as i64;

    // Export 1: StaticMeshDescriptionBulkData
    let exp1_off = w.position();
    pkg.exports[1].serial_offset = exp1_off as i64;
    w.write_u8(0); // EClassSerializationControlExtension
    write_fname(&mut w, 0); // None
    w.write_i32(0); // ObjectGuid
                    // FEditorBulkData stored in FPackageTrailer (flag 1<<9)
    w.write_u32(1 << 9);
    w.write_bytes(&[0u8; 16]); // BulkDataId
    w.write_bytes(&payload_id);
    w.write_i64(md_bytes.len() as i64);
    w.write_bytes(&[0u8; 16]); // Guid
    w.write_bool32(false); // bGuidIsHash
    pkg.exports[1].serial_size = (w.position() - exp1_off) as i64;

    // FPackageTrailer v2 at EOF
    let trailer_pos = w.position();
    w.write_u64(0xD1C4_3B2E_80A5_F697); // TRAILER_HEADER_TAG
    w.write_u32(2); // version
    let hdr_len_pos = w.position();
    w.write_u32(0); // HeaderLen (patched)
    w.write_u64(cbuf_bytes.len() as u64);
    w.write_i32(1); // NumPayloads = 1
    w.write_bytes(&payload_id);
    w.write_i64(0); // offset relative to payloads_base
    w.write_u64(cbuf_bytes.len() as u64);
    w.write_u64(md_bytes.len() as u64);
    w.write_u16(0);
    w.write_u16(0);
    w.write_u8(0); // AccessMode = 0 (local)
    let hdr_len = (w.position() - trailer_pos) as u32;
    w.patch_bytes(hdr_len_pos, &hdr_len.to_le_bytes());
    w.write_bytes(&cbuf_bytes);
    w.write_u64(0x29BF_CA04_5138_DE76); // TRAILER_FOOTER_TAG
    let trailer_len = w.position() - trailer_pos + 12; // includes TrailerLen(8) + PACKAGE_FILE_TAG(4)
    w.write_u64(trailer_len);
    w.write_u32(PACKAGE_FILE_TAG);

    let data = w.into_bytes();
    let mesh = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap();
    assert_eq!(mesh.vertices.len(), 3);
    assert_eq!(mesh.indices, vec![0, 1, 2]);
    // PolygonGroup 0 ("SlotHero") must map to StaticMaterials slot 1 (-4)!
    assert_eq!(mesh.sections[0].material_index, 1);
    assert_eq!(mesh.materials.len(), 2);
    assert_eq!(mesh.materials[0].texture_ref, -3);
    assert_eq!(mesh.materials[1].texture_ref, -4);
    assert_valid_static_mesh(&mesh, "ue56_mesh_description_trailer");
}

#[test]
fn uncooked_cached_editor_render_data_fallback_decodes() {
    let mut pkg = make_pkg(
        522,
        0,
        0,
        vec!["None"],
        vec![],
        vec![("SM_CachedRenderData", -1)],
    );
    let mut w = BinaryWriter::new();
    write_fname(&mut w, 0);
    w.write_i32(0);
    w.write_bytes(&[0, 0]);
    w.write_bool32(false); // !bCooked
    w.write_i32(0); // BodySetup
    w.write_i32(0); // NavCollision
    write_fstring_fixed(&mut w, "");
    w.write_u32(0);
    w.write_bytes(&[0u8; 16]);
    w.write_i32(0); // Sockets
                    // No SourceModels, followed by cached UE4 FStaticMeshRenderData (1 inline LOD0)
    w.write_i32(1); // 1 LOD
    w.write_bytes(&[0, 0]); // LOD strip
    w.write_i32(1); // 1 section
    w.write_i32(0); // material_index
    w.write_i32(0); // first_index
    w.write_i32(1); // num_tris
    w.write_i32(0);
    w.write_i32(2);
    w.write_bool32(true);
    w.write_bool32(true);
    w.write_bool32(false); // bForceOpaque (4.25+)
    w.write_bool32(true); // bVisibleInRayTracing (4.26+)
    w.write_f32(1.0); // MaxDeviation
    w.write_bool32(false); // cooked_out
    w.write_bool32(true); // inlined
    w.write_bytes(&[0, 0]); // SerializeBuffers strip
                            // PositionVertexBuffer
    w.write_i32(12);
    w.write_i32(3);
    w.write_i32(12);
    w.write_i32(3);
    for p in [[0.0f32, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]] {
        w.write_f32(p[0]);
        w.write_f32(p[1]);
        w.write_f32(p[2]);
    }
    // StaticMeshVertexBuffer (4.20+: xor=true, high=false -> 8B tangents, full_uvs=true -> 8B UVs)
    w.write_bytes(&[0, 0]);
    w.write_i32(1); // uv_sets
    w.write_i32(3); // n
    w.write_bool32(true); // full_uvs
    w.write_bool32(false); // high_precision
    w.write_i32(8);
    w.write_i32(3);
    for _ in 0..3 {
        w.write_bytes(&[0xFF, 0xFF, 0x7F, 0x7F]); // TangentX
        w.write_bytes(&[0xFF, 0xFF, 0x7F, 0x7F]); // TangentZ = [0, 0, 1] after xor 0x80
    }
    w.write_i32(8);
    w.write_i32(3);
    for uv in [[0.0f32, 0.0], [1.0, 0.0], [0.0, 1.0]] {
        w.write_f32(uv[0]);
        w.write_f32(uv[1]);
    }
    // ColorVertexBuffer
    w.write_bytes(&[0, 0]);
    w.write_i32(4);
    w.write_i32(0);
    // IndexBuffer
    w.write_bool32(false); // 16-bit
    w.write_i32(2);
    w.write_i32(3);
    for idx in [0u16, 1, 2] {
        w.write_u16(idx);
    }
    w.write_bool32(false); // bShouldExpandTo32Bit

    let data = w.into_bytes();
    pkg.exports[0].serial_size = data.len() as i64;
    let mesh = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap();
    assert_eq!(mesh.vertices.len(), 3);
    assert_eq!(mesh.indices, vec![0, 1, 2]);
    assert_valid_static_mesh(&mesh, "uncooked_cached_render_data");
}

#[test]
fn real_cooked_ue51_clay_sphere_baseline() {
    let _g = UE_VER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(p) = unrealizer_core::test_support::test_asset(
        env!("CARGO_MANIFEST_DIR"),
        "ue5/cooked/Clay/Sphere.uasset",
    ) else {
        return;
    };
    let Some(usmap) = unrealizer_core::test_support::test_asset(
        env!("CARGO_MANIFEST_DIR"),
        "ue5/cooked/Clay/Clay.usmap",
    ) else {
        return;
    };
    set_default(Some(ue(5, 1)));
    set_default_path(usmap);
    let (pkg, data) = Package::open(&p).unwrap();
    let e = pkg
        .exports
        .iter()
        .find(|e| export_class_name(&pkg, e) == "StaticMesh")
        .unwrap();
    let mesh = read_static_mesh(&pkg, e, &data, None).unwrap();
    assert_valid_static_mesh(&mesh, "Clay/Sphere");
}

fn wrap_raw_mesh_static_mesh_pkg(raw: &[u8]) -> (Package, Vec<u8>) {
    let names = vec![
        "None",
        "SourceModels",
        "ArrayProperty",
        "StructProperty",
        "StaticMeshSourceModel",
    ];
    let mut pkg = make_pkg(
        508,
        0,
        0,
        names,
        vec![cv(EDITOR_GUID, 9), cv(RENDER_GUID, 10), cv(RELEASE_GUID, 4)],
        vec![("SM_RawPoison", -1)],
    );
    let mut w = BinaryWriter::new();
    let mut sm_val = BinaryWriter::new();
    sm_val.write_i32(1);
    write_fname(&mut sm_val, 1);
    write_fname(&mut sm_val, 3);
    sm_val.write_i32(8);
    sm_val.write_i32(0);
    write_fname(&mut sm_val, 4);
    sm_val.write_bytes(&[0u8; 16]);
    sm_val.write_u8(0);
    write_fname(&mut sm_val, 0);
    let sm_bytes = sm_val.into_bytes();
    write_fname(&mut w, 1);
    write_fname(&mut w, 2);
    w.write_i32(sm_bytes.len() as i32);
    w.write_i32(0);
    write_fname(&mut w, 3);
    w.write_u8(0);
    w.write_bytes(&sm_bytes);
    write_fname(&mut w, 0);
    w.write_i32(0);
    w.write_bytes(&[0, 0]);
    w.write_bool32(false);
    w.write_i32(0);
    w.write_i32(0);
    write_fstring_fixed(&mut w, "");
    w.write_u32(0);
    w.write_bytes(&[0u8; 16]);
    w.write_i32(0);
    w.write_u32(1 << 6); // FORCE_INLINE
    w.write_i32(raw.len() as i32);
    w.write_u32(raw.len() as u32);
    w.write_i64(0);
    w.write_bytes(raw);
    w.write_bytes(&[0u8; 16]);
    w.write_bool32(false);
    w.write_i32(0); // SectionInfoMap
    w.write_bool32(false);
    w.write_i32(0); // StaticMaterials
    let data = w.into_bytes();
    pkg.exports[0].serial_size = data.len() as i64;
    (pkg, data)
}

#[test]
fn static_mesh_poisoned_material_index_rejected_without_oom() {
    // 1. FRawMesh with FaceMaterialIndices[0] = 500_000 -> Err(InvalidData), no multi-slot OOM
    let mut raw = build_raw_mesh_payload(0);
    // Offset 12 in build_raw_mesh_payload(0): version(4)+licensee(4)+count(4)=12 -> FaceMaterialIndices[0]
    raw[12..16].copy_from_slice(&500_000i32.to_le_bytes());
    let (pkg, data) = wrap_raw_mesh_static_mesh_pkg(&raw);
    let err = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap_err();
    assert!(matches!(err, ParseError::InvalidData { .. }), "{err:?}");

    // Negative FRawMesh FaceMaterialIndices still normalize to slot 0
    raw[12..16].copy_from_slice(&(-1i32).to_le_bytes());
    raw[16..20].copy_from_slice(&(-2i32).to_le_bytes());
    let (pkg_neg, data_neg) = wrap_raw_mesh_static_mesh_pkg(&raw);
    let mesh_neg = read_static_mesh(&pkg_neg, &pkg_neg.exports[0], &data_neg, None).unwrap();
    assert_eq!(mesh_neg.materials.len(), 1);
    assert_eq!(mesh_neg.sections[0].material_index, 0);

    // 2. Cooked FStaticMeshSection with material_index = 0x7FFF_FFFF -> Err(InvalidData)
    let mut c_pkg = make_pkg(
        522,
        1008,
        0x8000_0000,
        vec!["None"],
        vec![],
        vec![("SM_CookedPoison", -1)],
    );
    let mut cw = BinaryWriter::new();
    write_fname(&mut cw, 0);
    cw.write_i32(0);
    cw.write_bytes(&[1, 0]);
    cw.write_bool32(true);
    cw.write_i32(0);
    cw.write_i32(0);
    cw.write_bytes(&[0u8; 16]);
    cw.write_i32(0);
    cw.write_i32(1); // 1 LOD
    cw.write_bytes(&[0, 0]);
    cw.write_i32(1); // 1 section
    cw.write_i32(i32::MAX); // poisoned material_index
    cw.write_i32(0);
    cw.write_i32(1);
    cw.write_i32(0);
    cw.write_i32(2);
    cw.write_bool32(true);
    cw.write_bool32(true);
    cw.write_bool32(false);
    cw.write_bool32(true);
    cw.write_f32(1.0);
    cw.write_bool32(true);
    cw.write_bool32(true);
    let c_data = cw.into_bytes();
    c_pkg.exports[0].serial_size = c_data.len() as i64;
    let err = read_static_mesh(&c_pkg, &c_pkg.exports[0], &c_data, None).unwrap_err();
    assert!(matches!(err, ParseError::InvalidData { .. }), "{err:?}");

    // 3. UE5.6 FMeshDescription with PolygonGroupIndex = 0x7FFF_FFFF -> Err(InvalidData)
    let (md_pkg, md_data) = build_ue56_mesh_desc_pkg(3, 1, "SlotA", 0x7FFF_FFFF);
    let err = read_static_mesh(&md_pkg, &md_pkg.exports[0], &md_data, None).unwrap_err();
    assert!(matches!(err, ParseError::InvalidData { .. }), "{err:?}");
}

fn build_ue56_mesh_desc_pkg(
    pg_entry_elems: i32,
    pg_num_names: u32,
    pg_name: &str,
    tri_pg_idx: i32,
) -> (Package, Vec<u8>) {
    let mut md = BinaryWriter::new();
    md.write_i32(4);

    write_fstring_fixed(&mut md, "Vertices");
    md.write_i32(1);
    write_bit_array(&mut md, 3, &[0, 1, 2]);
    md.write_i32(0);
    md.write_i32(3);
    md.write_i32(1);
    write_fstring_fixed(&mut md, "Position");
    md.write_u32(1);
    md.write_u32(1);
    md.write_i32(3);
    md.write_i32(1);
    md.write_u32(1);
    md.write_i32(12);
    md.write_i32(3);
    for p in [[0.0f32, 0.0, 0.0], [100.0, 0.0, 0.0], [0.0, 100.0, 0.0]] {
        md.write_f32(p[0]);
        md.write_f32(p[1]);
        md.write_f32(p[2]);
    }
    md.write_bytes(&[0u8; 12]);
    md.write_u32(0);

    write_fstring_fixed(&mut md, "VertexInstances");
    md.write_i32(1);
    write_bit_array(&mut md, 3, &[0, 1, 2]);
    md.write_i32(0);
    md.write_i32(3);
    md.write_i32(1);
    write_fstring_fixed(&mut md, "VertexIndex");
    md.write_u32(4);
    md.write_u32(1);
    md.write_i32(3);
    md.write_i32(1);
    md.write_u32(1);
    md.write_i32(4);
    md.write_i32(3);
    for i in [0i32, 1, 2] {
        md.write_i32(i);
    }
    md.write_i32(-1);
    md.write_u32(0);

    write_fstring_fixed(&mut md, "Triangles");
    md.write_i32(1);
    write_bit_array(&mut md, 1, &[0]);
    md.write_i32(0);
    md.write_i32(1);
    md.write_i32(2);
    write_fstring_fixed(&mut md, "VertexInstanceIndex");
    md.write_u32(4);
    md.write_u32(3);
    md.write_i32(1);
    md.write_i32(1);
    md.write_u32(3);
    md.write_i32(4);
    md.write_i32(3);
    md.write_i32(0);
    md.write_i32(1);
    md.write_i32(2);
    md.write_i32(-1);
    md.write_u32(0);

    write_fstring_fixed(&mut md, "PolygonGroupIndex");
    md.write_u32(4);
    md.write_u32(1);
    md.write_i32(1);
    md.write_i32(1);
    md.write_u32(1);
    md.write_i32(4);
    md.write_i32(1);
    md.write_i32(tri_pg_idx);
    md.write_i32(0);
    md.write_u32(0);

    write_fstring_fixed(&mut md, "PolygonGroups");
    md.write_i32(1);
    write_bit_array(&mut md, 1, &[0]);
    md.write_i32(0);
    md.write_i32(pg_entry_elems);
    md.write_i32(1);
    write_fstring_fixed(&mut md, "ImportedMaterialSlotName");
    md.write_u32(6);
    md.write_u32(1);
    md.write_i32(pg_entry_elems);
    md.write_i32(1);
    md.write_u32(1);
    md.write_u32(pg_num_names);
    md.write_u32(1); // NumUniqueNames = 1
    write_fstring_fixed(&mut md, pg_name);
    write_fstring_fixed(&mut md, "None");
    md.write_u32(0);
    let md_bytes = md.into_bytes();

    let mut cbuf = BinaryWriter::new();
    let total_comp_size = (64 + md_bytes.len()) as u64;
    cbuf.write_bytes(&0xB775_6362u32.to_be_bytes());
    cbuf.write_bytes(&[0u8; 4]);
    cbuf.write_u8(0);
    cbuf.write_bytes(&[0u8; 3]);
    cbuf.write_u32(0);
    cbuf.write_bytes(&(md_bytes.len() as u64).to_be_bytes());
    cbuf.write_bytes(&total_comp_size.to_be_bytes());
    cbuf.write_bytes(&[0u8; 32]);
    cbuf.write_bytes(&md_bytes);
    let cbuf_bytes = cbuf.into_bytes();

    wrap_ue56_trailer_cbuf(&cbuf_bytes, md_bytes.len() as i64)
}

fn wrap_ue56_trailer_cbuf(cbuf_bytes: &[u8], payload_size: i64) -> (Package, Vec<u8>) {
    let payload_id = [0x55u8; 20];
    let names = vec![
        "None",
        "SourceModels",
        "ArrayProperty",
        "StructProperty",
        "StaticMeshSourceModel",
        "StaticMeshDescriptionBulkData",
        "ObjectProperty",
    ];
    let mut pkg = make_pkg(
        522,
        1018,
        0,
        names,
        vec![
            cv(EDITOR_GUID, 40),
            cv(RENDER_GUID, 49),
            cv(ENTERPRISE_GUID, 8),
            cv(UE5_MAIN_GUID, 127),
            cv(FORTNITE_GUID, 273),
        ],
        vec![
            ("SM_UE56Guard", -1),
            ("StaticMeshDescriptionBulkData_0", -2),
        ],
    );
    let mut w = BinaryWriter::new();
    w.write_u8(0);
    write_fname(&mut w, 1);
    write_fname(&mut w, 2);
    w.write_i32(1);
    write_fname(&mut w, 3);
    w.write_i32(1);
    write_fname(&mut w, 4);
    w.write_i32(0);
    let mut arr_val = BinaryWriter::new();
    arr_val.write_i32(1);
    write_fname(&mut arr_val, 5);
    write_fname(&mut arr_val, 6);
    arr_val.write_i32(0);
    arr_val.write_i32(4);
    arr_val.write_u8(0);
    arr_val.write_i32(2);
    write_fname(&mut arr_val, 0);
    let arr_bytes = arr_val.into_bytes();
    w.write_i32(arr_bytes.len() as i32);
    w.write_u8(0);
    w.write_bytes(&arr_bytes);
    write_fname(&mut w, 0);
    w.write_i32(0);
    w.write_bytes(&[0, 0]);
    w.write_bool32(false);
    w.write_i32(0);
    w.write_i32(0);
    w.write_bytes(&[0u8; 16]);
    w.write_i32(0);
    w.write_bool32(false);
    w.write_i32(0);
    pkg.exports[0].serial_size = w.position() as i64;

    let exp1_off = w.position();
    pkg.exports[1].serial_offset = exp1_off as i64;
    w.write_u8(0);
    write_fname(&mut w, 0);
    w.write_i32(0);
    w.write_u32(1 << 9);
    w.write_bytes(&[0u8; 16]);
    w.write_bytes(&payload_id);
    w.write_i64(payload_size);
    w.write_bytes(&[0u8; 16]);
    w.write_bool32(false);
    pkg.exports[1].serial_size = (w.position() - exp1_off) as i64;

    let trailer_pos = w.position();
    w.write_u64(0xD1C4_3B2E_80A5_F697);
    w.write_u32(2);
    let hdr_len_pos = w.position();
    w.write_u32(0);
    w.write_u64(cbuf_bytes.len() as u64);
    w.write_i32(1);
    w.write_bytes(&payload_id);
    w.write_i64(0);
    w.write_u64(cbuf_bytes.len() as u64);
    w.write_u64(payload_size as u64);
    w.write_u16(0);
    w.write_u16(0);
    w.write_u8(0);
    let hdr_len = (w.position() - trailer_pos) as u32;
    w.patch_bytes(hdr_len_pos, &hdr_len.to_le_bytes());
    w.write_bytes(cbuf_bytes);
    w.write_u64(0x29BF_CA04_5138_DE76);
    let trailer_len = w.position() - trailer_pos + 12;
    w.write_u64(trailer_len);
    w.write_u32(PACKAGE_FILE_TAG);

    (pkg, w.into_bytes())
}

#[test]
fn editor_bulk_corrupt_oodle_and_zero_block_compressed_buffer_fail_cleanly() {
    // 1. Corrupted Oodle FCompressedBuffer payload must return Err without oozextract panic
    let corrupt_oodle_block = [
        0xCCu8, 0x06, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x01, 0xFF, 0xFE, 0x80, 0x80, 0xFF, 0xFF, 0xFF,
        0xFF,
    ];
    let mut cbuf = BinaryWriter::new();
    let total_comp = (64 + 4 + corrupt_oodle_block.len()) as u64;
    cbuf.write_bytes(&0xB775_6362u32.to_be_bytes());
    cbuf.write_bytes(&[0u8; 4]);
    cbuf.write_u8(3); // Oodle
    cbuf.write_bytes(&[0u8; 2]);
    cbuf.write_u8(16); // block_size_exp = 16 (64 KiB)
    cbuf.write_u32(1u32.to_be()); // block_count = 1
    cbuf.write_bytes(&1024u64.to_be_bytes());
    cbuf.write_bytes(&total_comp.to_be_bytes());
    cbuf.write_bytes(&[0u8; 32]);
    cbuf.write_bytes(&(corrupt_oodle_block.len() as u32).to_be_bytes());
    cbuf.write_bytes(&corrupt_oodle_block);
    let (pkg, data) = wrap_ue56_trailer_cbuf(&cbuf.into_bytes(), 1024);
    let res = read_static_mesh(&pkg, &pkg.exports[0], &data, None);
    assert!(
        res.is_err(),
        "corrupted Oodle FCompressedBuffer must error cleanly"
    );

    // 2. Zero blocks with 512 MiB raw_len must fail immediately before allocating 512 MiB
    let mut zero_blk = BinaryWriter::new();
    zero_blk.write_bytes(&0xB775_6362u32.to_be_bytes());
    zero_blk.write_bytes(&[0u8; 4]);
    zero_blk.write_u8(3);
    zero_blk.write_bytes(&[0u8; 2]);
    zero_blk.write_u8(16);
    zero_blk.write_u32(0); // block_count = 0
    zero_blk.write_bytes(&(512u64 * 1024 * 1024).to_be_bytes());
    zero_blk.write_bytes(&64u64.to_be_bytes());
    zero_blk.write_bytes(&[0u8; 32]);
    let (pkg, data) = wrap_ue56_trailer_cbuf(&zero_blk.into_bytes(), 512 * 1024 * 1024);
    let err = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap_err();
    assert!(matches!(err, ParseError::InvalidData { .. }), "{err:?}");
}

#[test]
fn mesh_description_oversized_fname_array_rejected_cleanly() {
    // 1. PolygonGroups EntryNumElements=1, NumNames=200_000, NumUnique=1 (4 KB string) -> Err(InvalidData)
    let long_name = "A".repeat(4096);
    let (pkg, data) = build_ue56_mesh_desc_pkg(1, 200_000, &long_name, 0);
    let err = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap_err();
    assert!(matches!(err, ParseError::InvalidData { .. }), "{err:?}");

    // 2. Indexed NumUnique=2 bypass check (one 4 KB string + NumNames=20_000 1-byte indices -> 80 MB > 64 MiB)
    let mut md = BinaryWriter::new();
    md.write_i32(4);
    write_fstring_fixed(&mut md, "Vertices");
    md.write_i32(1);
    write_bit_array(&mut md, 3, &[0, 1, 2]);
    md.write_i32(0);
    md.write_i32(3);
    md.write_i32(1);
    write_fstring_fixed(&mut md, "Position");
    md.write_u32(1);
    md.write_u32(1);
    md.write_i32(3);
    md.write_i32(1);
    md.write_u32(1);
    md.write_i32(12);
    md.write_i32(3);
    for p in [[0.0f32, 0.0, 0.0], [100.0, 0.0, 0.0], [0.0, 100.0, 0.0]] {
        md.write_f32(p[0]);
        md.write_f32(p[1]);
        md.write_f32(p[2]);
    }
    md.write_bytes(&[0u8; 12]);
    md.write_u32(0);

    write_fstring_fixed(&mut md, "VertexInstances");
    md.write_i32(1);
    write_bit_array(&mut md, 3, &[0, 1, 2]);
    md.write_i32(0);
    md.write_i32(3);
    md.write_i32(1);
    write_fstring_fixed(&mut md, "VertexIndex");
    md.write_u32(4);
    md.write_u32(1);
    md.write_i32(3);
    md.write_i32(1);
    md.write_u32(1);
    md.write_i32(4);
    md.write_i32(3);
    for i in [0i32, 1, 2] {
        md.write_i32(i);
    }
    md.write_i32(-1);
    md.write_u32(0);

    write_fstring_fixed(&mut md, "Triangles");
    md.write_i32(1);
    write_bit_array(&mut md, 1, &[0]);
    md.write_i32(0);
    md.write_i32(1);
    md.write_i32(1);
    write_fstring_fixed(&mut md, "VertexInstanceIndex");
    md.write_u32(4);
    md.write_u32(3);
    md.write_i32(1);
    md.write_i32(1);
    md.write_u32(3);
    md.write_i32(4);
    md.write_i32(3);
    md.write_i32(0);
    md.write_i32(1);
    md.write_i32(2);
    md.write_i32(-1);
    md.write_u32(0);

    write_fstring_fixed(&mut md, "PolygonGroups");
    md.write_i32(1);
    write_bit_array(&mut md, 1, &[0]);
    md.write_i32(0);
    md.write_i32(20_000);
    md.write_i32(1);
    write_fstring_fixed(&mut md, "ImportedMaterialSlotName");
    md.write_u32(6); // FName
    md.write_u32(1);
    md.write_i32(20_000);
    md.write_i32(1);
    md.write_u32(1);
    md.write_u32(20_000); // NumNames = 20_000
    md.write_u32(2); // NumUniqueNames = 2
    write_fstring_fixed(&mut md, &long_name);
    write_fstring_fixed(&mut md, "Short");
    md.write_u8(0); // EIndexSize::U8
    md.write_bytes(&vec![0u8; 20_000]); // 20_000 * 4 KB = 80 MB > 64 MiB
    write_fstring_fixed(&mut md, "None");
    md.write_u32(0);

    let md_bytes = md.into_bytes();
    let mut cbuf = BinaryWriter::new();
    let total_comp_size = (64 + md_bytes.len()) as u64;
    cbuf.write_bytes(&0xB775_6362u32.to_be_bytes());
    cbuf.write_bytes(&[0u8; 4]);
    cbuf.write_u8(0);
    cbuf.write_bytes(&[0u8; 3]);
    cbuf.write_u32(0);
    cbuf.write_bytes(&(md_bytes.len() as u64).to_be_bytes());
    cbuf.write_bytes(&total_comp_size.to_be_bytes());
    cbuf.write_bytes(&[0u8; 32]);
    cbuf.write_bytes(&md_bytes);
    let (pkg2, data2) = wrap_ue56_trailer_cbuf(&cbuf.into_bytes(), md_bytes.len() as i64);
    let err2 = read_static_mesh(&pkg2, &pkg2.exports[0], &data2, None).unwrap_err();
    assert!(matches!(err2, ParseError::InvalidData { .. }), "{err2:?}");
}

#[test]
fn mesh_description_oversized_bitarray_num_bits_rejected_cleanly() {
    // 1. New format (UE5.6) BitArrayAlloc.num_bits > MAX_MD_ELEMENTS (16_777_216) -> Err(InvalidData)
    for bad_bits in [16_777_217i32, i32::MAX] {
        let mut md = BinaryWriter::new();
        md.write_i32(1); // 1 ElementType
        write_fstring_fixed(&mut md, "Vertices");
        md.write_i32(1);
        md.write_i32(bad_bits); // oversized num_bits before any word bytes
        let md_bytes = md.into_bytes();

        let mut cbuf = BinaryWriter::new();
        let total_comp_size = (64 + md_bytes.len()) as u64;
        cbuf.write_bytes(&0xB775_6362u32.to_be_bytes());
        cbuf.write_bytes(&[0u8; 4]);
        cbuf.write_u8(0);
        cbuf.write_bytes(&[0u8; 3]);
        cbuf.write_u32(0);
        cbuf.write_bytes(&(md_bytes.len() as u64).to_be_bytes());
        cbuf.write_bytes(&total_comp_size.to_be_bytes());
        cbuf.write_bytes(&[0u8; 32]);
        cbuf.write_bytes(&md_bytes);
        let (pkg, data) = wrap_ue56_trailer_cbuf(&cbuf.into_bytes(), md_bytes.len() as i64);
        let err = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap_err();
        assert!(matches!(err, ParseError::InvalidData { .. }), "{err:?}");
    }

    // 2. Legacy format (UE4.26) VertexInstanceArray BitArrayAlloc.num_bits = 16_777_217 -> Err(InvalidData)
    let mut md = BinaryWriter::new();
    write_bit_array(&mut md, 0, &[]); // VertexArray (empty)
    md.write_i32(16_777_217); // VertexInstanceArray oversized num_bits
    let md_bytes = md.into_bytes();

    let names = vec![
        "None",
        "SourceModels",
        "ArrayProperty",
        "StructProperty",
        "StaticMeshSourceModel",
    ];
    let mut pkg = make_pkg(
        519,
        0,
        0,
        names,
        vec![
            cv(EDITOR_GUID, 38),
            cv(RENDER_GUID, 44),
            cv(RELEASE_GUID, 29),
            cv(ENTERPRISE_GUID, 8),
        ],
        vec![("SM_UE426BitArrayOom", -1)],
    );
    let mut w = BinaryWriter::new();
    let mut sm_val = BinaryWriter::new();
    sm_val.write_i32(1);
    write_fname(&mut sm_val, 1);
    write_fname(&mut sm_val, 3);
    sm_val.write_i32(8);
    sm_val.write_i32(0);
    write_fname(&mut sm_val, 4);
    sm_val.write_bytes(&[0u8; 16]);
    sm_val.write_u8(0);
    write_fname(&mut sm_val, 0);
    let sm_bytes = sm_val.into_bytes();
    write_fname(&mut w, 1);
    write_fname(&mut w, 2);
    w.write_i32(sm_bytes.len() as i32);
    w.write_i32(0);
    write_fname(&mut w, 3);
    w.write_u8(0);
    w.write_bytes(&sm_bytes);
    write_fname(&mut w, 0);
    w.write_i32(0);
    w.write_bytes(&[0, 0]);
    w.write_bool32(false);
    w.write_i32(0);
    w.write_i32(0);
    write_fstring_fixed(&mut w, "");
    w.write_u32(0);
    w.write_bytes(&[0u8; 16]);
    w.write_i32(0);
    w.write_bool32(true);
    w.write_u32(1 << 6);
    w.write_i32(md_bytes.len() as i32);
    w.write_u32(md_bytes.len() as u32);
    w.write_i64(0);
    w.write_bytes(&md_bytes);
    w.write_bytes(&[0u8; 16]);
    w.write_bool32(false);
    let data = w.into_bytes();
    pkg.exports[0].serial_size = data.len() as i64;
    let err = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap_err();
    assert!(matches!(err, ParseError::InvalidData { .. }), "{err:?}");
}

#[test]
fn uncooked_ue422_polygon_fan_triangulation_is_deterministic() {
    // Build UE4.22 (ed_ver=28 < 35, rel_ver=16 < 17) FMeshDescription with 6 polygons (mix of 3-gons & 4-gon)
    let mut md = BinaryWriter::new();
    // 1. VertexArray (6 vertices)
    write_bit_array(&mut md, 6, &[0, 1, 2, 3, 4, 5]);
    for _ in 0..6 {
        md.write_i32(0); // VertexInstanceIDs (rel_ver < 17)
        md.write_i32(0); // ConnectedEdgeIDs
    }
    // 2. VertexInstanceArray (6 vertex instances -> vertices 0..6)
    write_bit_array(&mut md, 6, &[0, 1, 2, 3, 4, 5]);
    for vi in 0..6i32 {
        md.write_i32(vi);
        md.write_i32(0); // ConnectedPolygons_DISCARD
    }
    // 3. EdgeArray (empty)
    write_bit_array(&mut md, 0, &[]);
    // 4. PolygonArray (6 polygons: poly 0 is a 4-gon, polys 1..5 are 3-gons)
    write_bit_array(&mut md, 6, &[0, 1, 2, 3, 4, 5]);
    let poly_vis: [&[i32]; 6] = [
        &[0, 1, 2, 3],
        &[0, 2, 4],
        &[1, 3, 5],
        &[2, 4, 5],
        &[0, 3, 5],
        &[1, 2, 5],
    ];
    for vis in poly_vis {
        md.write_i32(vis.len() as i32);
        for &v in vis {
            md.write_i32(v);
        }
        md.write_i32(0); // HoleContours (ed_ver < 30)
        md.write_i32(0); // Triangles_DISCARD (rel_ver < 17)
        md.write_i32(0); // PolygonGroupID
    }
    // 5. PolygonGroupArray (1 group)
    write_bit_array(&mut md, 1, &[0]);
    md.write_i32(0); // Polygons (rel_ver < 17)

    // 6. 5 TAttributesSets (ed_ver=28 >= 26, rel_ver=16 < 17 -> non-bulk arrays)
    // VertexAttributesSet: Position
    md.write_i32(6);
    md.write_i32(1);
    write_fstring_fixed(&mut md, "Position");
    md.write_u32(1);
    md.write_i32(6);
    md.write_i32(1);
    md.write_i32(6);
    for p in [
        [0.0f32, 0.0, 0.0],
        [10.0, 0.0, 0.0],
        [10.0, 10.0, 0.0],
        [0.0, 10.0, 0.0],
        [20.0, 5.0, 0.0],
        [5.0, 20.0, 0.0],
    ] {
        md.write_f32(p[0]);
        md.write_f32(p[1]);
        md.write_f32(p[2]);
    }
    md.write_bytes(&[0u8; 12]);
    md.write_u32(0);
    // VertexInstanceAttributesSet, EdgeAttributesSet, PolygonAttributesSet, PolygonGroupAttributesSet (empty)
    for n in [6i32, 0, 0, 1] {
        md.write_i32(n);
        md.write_i32(0);
    }
    let md_bytes = md.into_bytes();

    let names = vec![
        "None",
        "SourceModels",
        "ArrayProperty",
        "StructProperty",
        "StaticMeshSourceModel",
    ];
    let mut pkg = make_pkg(
        517,
        0,
        0,
        names,
        vec![
            cv(EDITOR_GUID, 28),
            cv(RENDER_GUID, 27),
            cv(RELEASE_GUID, 16),
            cv(FORTNITE_GUID, 14),
        ],
        vec![("SM_UE422Det", -1)],
    );
    let mut w = BinaryWriter::new();
    let mut sm_val = BinaryWriter::new();
    sm_val.write_i32(1);
    write_fname(&mut sm_val, 1);
    write_fname(&mut sm_val, 3);
    sm_val.write_i32(8);
    sm_val.write_i32(0);
    write_fname(&mut sm_val, 4);
    sm_val.write_bytes(&[0u8; 16]);
    sm_val.write_u8(0);
    write_fname(&mut sm_val, 0);
    let sm_bytes = sm_val.into_bytes();
    write_fname(&mut w, 1);
    write_fname(&mut w, 2);
    w.write_i32(sm_bytes.len() as i32);
    w.write_i32(0);
    write_fname(&mut w, 3);
    w.write_u8(0);
    w.write_bytes(&sm_bytes);
    write_fname(&mut w, 0);
    w.write_i32(0);
    w.write_bytes(&[0, 0]);
    w.write_bool32(false);
    w.write_i32(0);
    w.write_i32(0);
    write_fstring_fixed(&mut w, "");
    w.write_u32(0);
    w.write_bytes(&[0u8; 16]);
    w.write_i32(0);
    w.write_bool32(true); // bIsValid
    w.write_u32(1 << 6); // FORCE_INLINE
    w.write_i32(md_bytes.len() as i32);
    w.write_u32(md_bytes.len() as u32);
    w.write_i64(0);
    w.write_bytes(&md_bytes);
    w.write_bool32(false); // bHasSpeedTreeWind
    w.write_i32(1); // StaticMaterials[1]
    w.write_i32(-3);
    write_fname(&mut w, 0);
    write_fname(&mut w, 0);
    w.write_bytes(&[0u8; 24]);

    let data = w.into_bytes();
    pkg.exports[0].serial_size = data.len() as i64;

    let first = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap();
    assert_eq!(first.indices.len(), 7 * 3); // 4-gon (2 tris) + 5 3-gons = 7 tris
    assert_valid_static_mesh(&first, "ue422_poly_fan_deterministic");
    for run in 1..10 {
        let next = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap();
        assert_eq!(
            next.indices, first.indices,
            "UE4.22 polygon fan triangulation order differed on run {run}"
        );
    }
}

#[test]
fn opaque_source_models_multi_mesh_does_not_steal_sibling_bulk_data() {
    // Build a valid UE5.6 FMeshDescription payload for SM_Owner (Export 1 -> Bulk Export 2).
    let mut md = BinaryWriter::new();
    md.write_i32(4);
    write_fstring_fixed(&mut md, "Vertices");
    md.write_i32(1);
    write_bit_array(&mut md, 3, &[0, 1, 2]);
    md.write_i32(0);
    md.write_i32(3);
    md.write_i32(1);
    write_fstring_fixed(&mut md, "Position");
    md.write_u32(1);
    md.write_u32(1);
    md.write_i32(3);
    md.write_i32(1);
    md.write_u32(1);
    md.write_i32(12);
    md.write_i32(3);
    for p in [[0.0f32, 0.0, 0.0], [100.0, 0.0, 0.0], [0.0, 100.0, 0.0]] {
        md.write_f32(p[0]);
        md.write_f32(p[1]);
        md.write_f32(p[2]);
    }
    md.write_bytes(&[0u8; 12]);
    md.write_u32(0);

    write_fstring_fixed(&mut md, "VertexInstances");
    md.write_i32(1);
    write_bit_array(&mut md, 3, &[0, 1, 2]);
    md.write_i32(0);
    md.write_i32(3);
    md.write_i32(1);
    write_fstring_fixed(&mut md, "VertexIndex");
    md.write_u32(4);
    md.write_u32(1);
    md.write_i32(3);
    md.write_i32(1);
    md.write_u32(1);
    md.write_i32(4);
    md.write_i32(3);
    for i in [0i32, 1, 2] {
        md.write_i32(i);
    }
    md.write_i32(-1);
    md.write_u32(0);

    write_fstring_fixed(&mut md, "Triangles");
    md.write_i32(1);
    write_bit_array(&mut md, 1, &[0]);
    md.write_i32(0);
    md.write_i32(1);
    md.write_i32(1);
    write_fstring_fixed(&mut md, "VertexInstanceIndex");
    md.write_u32(4);
    md.write_u32(3);
    md.write_i32(1);
    md.write_i32(1);
    md.write_u32(3);
    md.write_i32(4);
    md.write_i32(3);
    md.write_i32(0);
    md.write_i32(1);
    md.write_i32(2);
    md.write_i32(-1);
    md.write_u32(0);

    write_fstring_fixed(&mut md, "PolygonGroups");
    md.write_i32(1);
    write_bit_array(&mut md, 1, &[0]);
    md.write_i32(0);
    md.write_i32(1);
    md.write_i32(0);
    let md_bytes = md.into_bytes();

    let mut cbuf = BinaryWriter::new();
    let total_comp_size = (64 + md_bytes.len()) as u64;
    cbuf.write_bytes(&0xB775_6362u32.to_be_bytes());
    cbuf.write_bytes(&[0u8; 4]);
    cbuf.write_u8(0);
    cbuf.write_bytes(&[0u8; 3]);
    cbuf.write_u32(0);
    cbuf.write_bytes(&(md_bytes.len() as u64).to_be_bytes());
    cbuf.write_bytes(&total_comp_size.to_be_bytes());
    cbuf.write_bytes(&[0u8; 32]);
    cbuf.write_bytes(&md_bytes);
    let cbuf_bytes = cbuf.into_bytes();
    let payload_id = [0x66u8; 20];

    let names = vec!["None", "SourceModels", "LazyObjectProperty"];
    let mut pkg = make_pkg(
        522,
        1018,
        0,
        names,
        vec![
            cv(EDITOR_GUID, 40),
            cv(RENDER_GUID, 49),
            cv(ENTERPRISE_GUID, 8),
            cv(UE5_MAIN_GUID, 127),
            cv(FORTNITE_GUID, 273),
        ],
        vec![
            ("SM_Orphan", -1),
            ("SM_Owner", -1),
            ("StaticMeshDescriptionBulkData_Owner", -2),
            ("StaticMeshDescriptionBulkData_Null", -2),
        ],
    );
    // Export 2 belongs to SM_Owner (Export 1 -> 0-based Export(1)); Export 3 has Null outer.
    pkg.exports[2].outer = ObjectRef::Export(1);
    pkg.exports[3].outer = ObjectRef::Null;

    let write_sm_opaque = |w: &mut BinaryWriter| {
        w.write_u8(0); // EClassSerializationControlExtension
                       // SourceModels as LazyObjectProperty -> decodes to Prop::Opaque
        write_fname(w, 1);
        write_fname(w, 2);
        w.write_i32(0); // inner_count
        w.write_i32(16); // size
        w.write_u8(0); // flags
        w.write_bytes(&[0u8; 16]);
        write_fname(w, 0); // None
        w.write_i32(0); // ObjectGuid
        w.write_bytes(&[0, 0]);
        w.write_bool32(false); // !bCooked
        w.write_i32(0); // BodySetup
        w.write_i32(0); // NavCollision
        w.write_bytes(&[0u8; 16]); // LightingGuid
        w.write_i32(0); // Sockets
        w.write_bool32(false); // bHasSpeedTreeWind
        w.write_i32(1); // StaticMaterials[1] with mat_ref = i32::MIN (tests safe -mref - 1)
        w.write_i32(i32::MIN);
        write_fname(w, 0);
        write_fname(w, 0);
        w.write_bytes(&[0u8; 24]);
        w.write_i32(0); // OverlayMaterialInterface
    };

    let mut w = BinaryWriter::new();
    pkg.exports[0].serial_offset = w.position() as i64;
    write_sm_opaque(&mut w);
    pkg.exports[0].serial_size = w.position() as i64 - pkg.exports[0].serial_offset;

    pkg.exports[1].serial_offset = w.position() as i64;
    write_sm_opaque(&mut w);
    pkg.exports[1].serial_size = w.position() as i64 - pkg.exports[1].serial_offset;

    for exp_idx in [2usize, 3] {
        let off = w.position();
        pkg.exports[exp_idx].serial_offset = off as i64;
        w.write_u8(0);
        write_fname(&mut w, 0);
        w.write_i32(0);
        w.write_u32(1 << 9); // trailer payload
        w.write_bytes(&[0u8; 16]);
        w.write_bytes(&payload_id);
        w.write_i64(md_bytes.len() as i64);
        w.write_bytes(&[0u8; 16]);
        w.write_bool32(false);
        pkg.exports[exp_idx].serial_size = (w.position() - off) as i64;
    }

    let trailer_pos = w.position();
    w.write_u64(0xD1C4_3B2E_80A5_F697);
    w.write_u32(2);
    let hdr_len_pos = w.position();
    w.write_u32(0);
    w.write_u64(cbuf_bytes.len() as u64);
    w.write_i32(1);
    w.write_bytes(&payload_id);
    w.write_i64(0);
    w.write_u64(cbuf_bytes.len() as u64);
    w.write_u64(md_bytes.len() as u64);
    w.write_u16(0);
    w.write_u16(0);
    w.write_u8(0);
    let hdr_len = (w.position() - trailer_pos) as u32;
    w.patch_bytes(hdr_len_pos, &hdr_len.to_le_bytes());
    w.write_bytes(&cbuf_bytes);
    w.write_u64(0x29BF_CA04_5138_DE76);
    let trailer_len = w.position() - trailer_pos + 12;
    w.write_u64(trailer_len);
    w.write_u32(PACKAGE_FILE_TAG);
    let data = w.into_bytes();

    // 1. SM_Orphan (Export 0) MUST NOT steal SM_Owner's Export(1) child OR the Null-outered export!
    let err = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap_err();
    assert!(
        matches!(err, ParseError::Unsupported(_)),
        "SM_Orphan should fail cleanly without stealing sibling bulk data: {err:?}"
    );

    // 2. SM_Owner (Export 1) resolves its own Export(1)-outered StaticMeshDescriptionBulkData cleanly.
    let owner_mesh = read_static_mesh(&pkg, &pkg.exports[1], &data, None).unwrap();
    assert_eq!(owner_mesh.vertices.len(), 3);
    assert_eq!(owner_mesh.indices, vec![0, 1, 2]);
    assert_valid_static_mesh(&owner_mesh, "opaque_source_models_owner");

    // 3. Single-mesh package with outer pointing to a non-matching export MUST NOT bind it.
    let mut single_pkg = make_pkg(
        522,
        1018,
        0,
        vec!["None", "SourceModels", "LazyObjectProperty"],
        vec![
            cv(EDITOR_GUID, 40),
            cv(RENDER_GUID, 49),
            cv(ENTERPRISE_GUID, 8),
            cv(UE5_MAIN_GUID, 127),
            cv(FORTNITE_GUID, 273),
        ],
        vec![
            ("SM_Single", -1),
            ("StaticMeshDescriptionBulkData_WrongOuter", -2),
        ],
    );
    single_pkg.exports[0].serial_offset = pkg.exports[0].serial_offset;
    single_pkg.exports[0].serial_size = pkg.exports[0].serial_size;
    single_pkg.exports[1].serial_offset = pkg.exports[2].serial_offset;
    single_pkg.exports[1].serial_size = pkg.exports[2].serial_size;
    single_pkg.exports[1].outer = ObjectRef::Export(99);
    let err_wrong_outer =
        read_static_mesh(&single_pkg, &single_pkg.exports[0], &data, None).unwrap_err();
    assert!(
        matches!(err_wrong_outer, ParseError::Unsupported(_)),
        "mismatched Export outer should be rejected: {err_wrong_outer:?}"
    );
}

#[test]
fn opaque_source_models_count_rejects_negative_and_absurd_counts() {
    let names = vec!["None", "SourceModels", "ArrayProperty", "StructProperty"];
    for bad_count in [-5i32, 100] {
        let mut pkg = make_pkg(
            508,
            0,
            0,
            names.clone(),
            vec![cv(EDITOR_GUID, 9), cv(RENDER_GUID, 10), cv(RELEASE_GUID, 4)],
            vec![("SM_BadOpaqueCount", -1)],
        );
        let mut w = BinaryWriter::new();
        write_fname(&mut w, 1); // SourceModels
        write_fname(&mut w, 2); // ArrayProperty
        w.write_i32(4); // size = 4 (too small for bad_count -> unread_array produces Prop::Opaque)
        w.write_i32(0); // array_idx
        write_fname(&mut w, 3); // StructProperty
        w.write_u8(0); // has_guid
        w.write_i32(bad_count);
        write_fname(&mut w, 0); // None
        w.write_i32(0); // ObjectGuid
        w.write_bytes(&[0, 0]);
        w.write_bool32(false);
        w.write_i32(0);
        w.write_i32(0);
        write_fstring_fixed(&mut w, "");
        w.write_u32(0);
        w.write_bytes(&[0u8; 16]);
        w.write_i32(0);
        let data = w.into_bytes();
        pkg.exports[0].serial_size = data.len() as i64;
        let err = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap_err();
        assert!(
            matches!(err, ParseError::InvalidData { .. }),
            "bad_count={bad_count} should return InvalidData, got {err:?}"
        );
    }
}

#[test]
fn nanite_ue56_ue57_ue58_fixup_hierarchy_tangents_and_colors_decode_cleanly() {
    // Helper to build a UE5.4/5.6/5.7/5.8 Nanite page exercising:
    // - UE5.6+ 14-bit NumVerts & bitfield shifts
    // - UE5.7+ FFixupChunk (non-zero group/part/parent/hierarchy/reconsider/cluster_indices),
    //   FPageDiskHeader (no DecodeInfoOffset), FClusterDiskHeader (40B with DecodeInfoOffset)
    // - b_has_tangents = true (tangent_precision = 8 -> 2 bytes/vert in Low+Mid)
    // - color_mode = 1 (variable vertex color -> 4 bytes/vert in Low)
    let build_page = |minor: u8| -> Vec<u8> {
        let is_55_plus = minor >= 5;
        let is_56_plus = minor >= 6;
        let is_57_plus = minor >= 7;
        let mut w = BinaryWriter::new();
        let verts = [
            ([0i32, 0, 0], [0.0f32, 0.0]),
            ([100, 0, 0], [1.0, 0.0]),
            ([0, 100, 0], [0.0, 1.0]),
        ];

        // 1. FFixupChunk
        w.write_u16(0x464E);
        if is_57_plus {
            w.write_u16(1); // num_group_fixups (16B)
            w.write_u16(1); // num_part_fixups (12B)
            w.write_u16(1); // num_clusters
            w.write_u16(1); // num_reconsider_pages (2B)
            w.write_u16(0); // pad
            w.write_u32(1); // num_parent_fixups (10B)
            w.write_u32(1); // num_hierarchy_locations (4B)
            w.write_u32(2); // num_cluster_indices (1B each)
            let fixup_skip = 16 + 12 + 10 + 4 + 2 + 2;
            w.write_bytes(&vec![0u8; fixup_skip]);
        } else {
            w.write_u16(1); // num_clusters
            w.write_u16(0);
            w.write_u16(0);
        }

        // 2. FPageDiskHeader
        let pdh_off = w.position() as usize;
        let pdh_pos = w.position();
        w.write_u32(1); // NumClusters
        w.write_u32(0); // NumRawFloat4s
        w.write_u32(0); // NumVertexRefs
        if !is_57_plus {
            w.write_u32(0); // DecodeInfoOffset
        }
        w.write_u32(0); // StripBitmaskOffset (patched)
        w.write_u32(0); // VertexRefBitmaskOffset (patched)

        // 3. FClusterDiskHeader[1]
        let cdh_pos = w.position();
        let cdh_size = if is_57_plus { 40 } else { 36 };
        w.write_bytes(&vec![0u8; cdh_size]);

        // 4. FPageGPUHeader
        let gpu_off = w.position() as usize;
        w.write_u32(1);
        w.write_u32(0);
        w.write_u32(0);
        w.write_u32(0);

        // 5. FPackedCluster[1]: 8 rows x 16 bytes
        let clus_off = w.position();
        w.write_bytes(&[0u8; 8 * 16]);

        // UVRanges (1 UV channel = 8B)
        let uv_range_abs = w.position() as usize;
        let min_zero = 1i32 << 19;
        let packed_uv = ((min_zero as u32) << 5) | 16u32;
        w.write_u32(packed_uv);
        w.write_u32(packed_uv);
        let decode_info_rel_gpu = (uv_range_abs - gpu_off) as u32;
        let decode_info_rel_pdh = (uv_range_abs - pdh_off) as u32;

        // StripBitmask (48B): 1 start tri [0, 1, 2]
        let strip_off = (w.position() as usize - pdh_off) as u32;
        w.write_u32(1);
        w.write_u32(0);
        w.write_u32(0);
        w.write_bytes(&[0u8; 36]);

        let idx_off = (w.position() as usize - pdh_off) as u32;
        w.write_u32(0);
        let pcm_off = (w.position() as usize - pdh_off) as u32;
        let vrb_off = (w.position() as usize - pdh_off) as u32;
        w.write_bytes(&[0u8; 32]);
        let vrd_off = (w.position() as usize - pdh_off) as u32;

        // LMH streams: Positions (2 planes), Normals (2 planes), Tangents (2 planes), Colors (1 plane), UVs (2 planes)
        let mut low = Vec::new();
        let mut mid = Vec::new();
        let mut prev_pos = [1i32 << 15; 3];
        for &(p, _) in &verts {
            for k in 0..3 {
                let zz = encode_zigzag(p[k].wrapping_sub(prev_pos[k]));
                prev_pos[k] = p[k];
                low.push((zz & 0xFF) as u8);
                mid.push(((zz >> 8) & 0xFF) as u8);
            }
        }
        let mut prev_norm = [0i32; 2];
        for _ in &verts {
            for prev in &mut prev_norm {
                let zz = encode_zigzag(255i32.wrapping_sub(*prev));
                *prev = 255;
                low.push((zz & 0xFF) as u8);
                mid.push(((zz >> 8) & 0xFF) as u8);
            }
        }
        // Tangents: 3 verts, 1 comp, 2 planes (tan_bytes = (8+1).div_ceil(8) = 2)
        for _ in &verts {
            low.push(0);
            mid.push(0);
        }
        // Variable Vertex Colors: 3 verts, 4 comps, 1 plane
        low.extend(std::iter::repeat_n(0u8, verts.len() * 4));
        // UVs: 3 verts, 2 comps, 2 planes
        let mut prev_uv = [0i32; 2];
        for &(_, uv) in &verts {
            for k in 0..2 {
                let enc = if (uv[k] - 1.0).abs() < 1e-4 {
                    encode_uv_float_one() - encode_uv_float_zero()
                } else {
                    0
                };
                let zz = encode_zigzag(enc.wrapping_sub(prev_uv[k]));
                prev_uv[k] = enc;
                low.push((zz & 0xFF) as u8);
                mid.push(((zz >> 8) & 0xFF) as u8);
            }
        }

        let low_off = (w.position() as usize - pdh_off) as u32;
        w.write_bytes(&low);
        let mid_off = (w.position() as usize - pdh_off) as u32;
        w.write_bytes(&mid);
        let high_off = (w.position() as usize - pdh_off) as u32;

        // Patch FPageDiskHeader
        let strip_field_off = if is_57_plus { 12 } else { 16 };
        w.patch_bytes(pdh_pos + strip_field_off, &strip_off.to_le_bytes());
        w.patch_bytes(pdh_pos + strip_field_off + 4, &vrb_off.to_le_bytes());

        // Patch FClusterDiskHeader
        let mut cdh_cursor = cdh_pos;
        if is_57_plus {
            w.patch_bytes(cdh_cursor, &decode_info_rel_pdh.to_le_bytes());
            cdh_cursor += 4;
        }
        w.patch_bytes(cdh_cursor, &idx_off.to_le_bytes());
        w.patch_bytes(cdh_cursor + 4, &pcm_off.to_le_bytes());
        w.patch_bytes(cdh_cursor + 8, &vrd_off.to_le_bytes());
        w.patch_bytes(cdh_cursor + 12, &low_off.to_le_bytes());
        w.patch_bytes(cdh_cursor + 16, &mid_off.to_le_bytes());
        w.patch_bytes(cdh_cursor + 20, &high_off.to_le_bytes());

        // Patch Cluster Header
        let num_verts_mask = if is_56_plus { 0x3FFFu32 } else { 0x1FFu32 };
        let w0 = (verts.len() as u32) & num_verts_mask;
        w.patch_bytes(clus_off, &w0.to_le_bytes());
        w.patch_bytes(clus_off + 4, &1u32.to_le_bytes());
        // Row 1: TangentPrecision = 8 (bits 28..31)
        let p_packed = 4u32
            | (20u32 << 3)
            | (16u32 << 9)
            | (16u32 << 14)
            | (16u32 << 19)
            | (9u32 << 24)
            | (8u32 << 28);
        w.patch_bytes(clus_off + 16 + 12, &p_packed.to_le_bytes());
        // Row 3: EdgeLength = -1.0f16
        w.patch_bytes(clus_off + 3 * 16 + 14, &f32_to_f16_bits(-1.0).to_le_bytes());
        // Row 5: bHasTangents=1 (bit 22), NumUVs=1 (bit 24 for 5.5+, 23 for 5.4), ColorMode=1 (bit 27 for 5.5+, 26 for 5.4)
        let a1 = if is_55_plus {
            (decode_info_rel_gpu & 0x3F_FFFF) | (1u32 << 22) | (1u32 << 24) | (1u32 << 27)
        } else {
            (decode_info_rel_gpu & 0x3F_FFFF) | (1u32 << 22) | (1u32 << 23) | (1u32 << 26)
        };
        w.patch_bytes(clus_off + 5 * 16 + 4, &a1.to_le_bytes());
        w.into_bytes()
    };

    // Exercise UE5.4 (1012), UE5.6 (1017), UE5.7 (1018), and UE5.8 (unversioned ue(5, 8)) with non-zero HierarchyNodes!
    for minor in [4u8, 6, 7, 8] {
        let ue5_ver = match minor {
            4 => 1012,
            6 => 1017,
            _ => 1018,
        };
        let root_page = build_page(minor);
        let mut pkg = make_pkg(
            522,
            ue5_ver,
            0x8000_0000,
            vec!["None"],
            vec![],
            vec![("SM_Nanite5x", -1)],
        );
        if minor == 8 {
            pkg.header.unversioned = true;
        }
        let mut w = BinaryWriter::new();
        w.write_u8(0); // EClassSerializationControlExtension
        write_fname(&mut w, 0);
        w.write_i32(0); // ObjectGuid
        w.write_bytes(&[1, 0]);
        w.write_bool32(true);
        w.write_i32(0);
        w.write_i32(0);
        w.write_bytes(&[0u8; 16]);
        w.write_i32(0);
        w.write_i32(0); // LODResources
        w.write_u8(0); // NumInlinedLODs

        // Nanite::FResources
        w.write_bytes(&[0, 0]);
        w.write_u32(1);
        w.write_u32(1 << 5); // UNUSED StreamablePages
        w.write_i32(0);
        w.write_u32(0);
        w.write_i64(0);
        w.write_i32(root_page.len() as i32);
        w.write_bytes(&root_page);
        w.write_i32(1); // 1 root page state
        w.write_u32(0);
        w.write_u32(root_page.len() as u32);
        w.write_u32(root_page.len() as u32);
        w.write_u32(0);
        w.write_u16(0);
        w.write_u8(0);
        w.write_u8(0);

        // Non-zero HierarchyNodes (2 nodes) & HierarchyRootOffsets (1 offset)
        let slice_misc2_bytes = if minor >= 8 {
            12usize
        } else if minor >= 7 {
            8usize
        } else {
            4usize
        };
        let node_bytes = (48 + slice_misc2_bytes) * 4;
        w.write_i32(2);
        w.write_bytes(&vec![0u8; 2 * node_bytes]);
        w.write_i32(1);
        w.write_u32(0);
        w.write_i32(0); // PageDependencies
        if minor >= 6 {
            w.write_i32(1); // AssemblyTransforms (1 * 48B)
            w.write_bytes(&[0u8; 48]);
            if minor >= 7 {
                w.write_i32(1); // BoneAttach (4B)
                w.write_u32(0);
                if minor >= 8 {
                    w.write_i32(1); // BoneIndices (4B)
                    w.write_u32(0);
                }
                w.write_i32(1); // PageRange (4B)
                w.write_u32(0);
            }
            w.write_bytes(&[0u8; 28]); // MeshBounds
        }
        if minor < 8 {
            w.write_i32(1); // ImposterAtlas (1 * 2B)
            w.write_u16(0);
        }
        w.write_i32(1); // NumRootPages
        w.write_i32(0); // PositionPrecision
        w.write_i32(9); // NormalPrecision
        w.write_u32(1);
        w.write_u32(3);
        if minor < 6 {
            w.write_u16(1);
            w.write_u16(1);
        }
        w.write_u32(1); // NumClusters
        if minor >= 7 {
            w.write_u64(0); // VoxelMaterialsMask
        }
        if minor >= 8 {
            w.write_u32(0); // NumInputCurves
        }

        let data = w.into_bytes();
        pkg.exports[0].serial_size = data.len() as i64;
        let mesh = if minor == 8 {
            let _g = UE_VER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            set_default(Some(ue(5, 8)));
            let res = read_static_mesh(&pkg, &pkg.exports[0], &data, None);
            set_default(None);
            res
        } else {
            read_static_mesh(&pkg, &pkg.exports[0], &data, None)
        }
        .unwrap_or_else(|e| panic!("ue5.{minor} failed: {e}"));
        assert_eq!(mesh.vertices.len(), 3);
        assert_eq!(mesh.indices, vec![0, 1, 2]);
        assert_eq!(mesh.vertices[1].position, [100.0, 0.0, 0.0]);
        assert_eq!(mesh.vertices[1].uv, [1.0, 0.0]);
        assert_valid_static_mesh(&mesh, &format!("nanite_ue5_{minor}"));
    }
}

#[test]
fn nanite_ue53_vertex_refs_tangents_colors_uvrange_old_gap_and_wrap_decode() {
    // Build a UE5.3 (ue5=1010) Nanite page with 2 clusters:
    // - Cluster 0 (non-leaf): 3 non-ref verts, tangents + variable colors, FUVRange_Old gap logic (raw_u > gap_start)
    // - Cluster 1 (leaf): 3 verts where vertex 0 is a vertex-ref to Cluster 0's vert 1 ([50,0,0])!
    // Also verify FUVRange_Old wrapping overflow (gap_length = u32::MAX, min = i32::MAX) does not panic.
    let build_ue53_page = |gap_length: u32, min_uv: i32| -> Vec<u8> {
        let mut pw = BinaryWriter::new();
        // FFixupChunk (UE5.3): magic + NumClusters + NumHier + NumClusFix
        pw.write_u16(0x464E);
        pw.write_u16(2);
        pw.write_u16(0);
        pw.write_u16(0);

        let pdh_off = pw.position() as usize;
        let pdh_pos = pw.position();
        pw.write_u32(0); // GpuSize
        pw.write_u32(2); // NumClusters = 2
        pw.write_u32(0); // NumRawFloat4s
        pw.write_u32(1); // NumTexCoords
        pw.write_u32(1); // Page NumVertexRefs = 1
        pw.write_u32(0); // DecodeInfoOffset
        pw.write_u32(0); // StripBitmaskOffset (patched)
        pw.write_u32(0); // VertexRefBitmaskOffset (patched)

        let cdh_pos = pw.position();
        pw.write_bytes(&[0u8; 2 * 32]); // 2 FClusterDiskHeaders (<5.4: 32B each)

        let gpu_off = pw.position() as usize;
        pw.write_u32(2); // GPU NumClusters = 2
        pw.write_u32(0);
        pw.write_u32(0);
        pw.write_u32(0);

        let clus_off = pw.position() as usize;
        pw.write_bytes(&[0u8; 2 * 7 * 16]); // 2 clusters * 7 rows

        // FUVRange_Old for Cluster 0 and Cluster 1 (32B each)
        let mut dec_offs = [0u32; 2];
        for off in &mut dec_offs {
            *off = (pw.position() as usize - gpu_off) as u32;
            pw.write_i32(min_uv);
            pw.write_i32(min_uv);
            pw.write_u32(1); // GapStart[0] = 1
            pw.write_u32(1); // GapStart[1] = 1
            pw.write_u32(gap_length);
            pw.write_u32(gap_length);
            pw.write_i32(1); // Precision = 1 -> scale = 0.5
            pw.write_u32(0);
        }

        // StripBitmask (2 * 48B)
        let strip_off = (pw.position() as usize - pdh_off) as u32;
        for _ in 0..2 {
            pw.write_u32(1);
            pw.write_u32(0);
            pw.write_u32(0);
            pw.write_bytes(&[0u8; 36]);
        }

        let idx0_off = (pw.position() as usize - pdh_off) as u32;
        pw.write_u32(0);
        let idx1_off = (pw.position() as usize - pdh_off) as u32;
        pw.write_u32(0);

        let pcm_off = (pw.position() as usize - pdh_off) as u32;
        pw.write_u32(0); // PageClusterMap[0]: parent_page_index=0, src_cluster=0

        // VertexRefBitmask (2 * 32B): Cluster 0 has no refs; Cluster 1 has vert 0 as ref (bit 0)
        let vrb_off = (pw.position() as usize - pdh_off) as u32;
        pw.write_bytes(&[0u8; 32]);
        pw.write_u32(1);
        pw.write_bytes(&[0u8; 28]);

        // VertexRefData: PageClusterIndex[1] (=0) then SrcCodedVertexIndex[1] (=1 -> Cluster 0's non-ref vert 1!)
        let vrd_off = (pw.position() as usize - pdh_off) as u32;
        pw.write_u8(0); // PageClusterIndex = 0
        pw.write_u8(1); // SrcCodedVertexIndex = 1
        while !(pw.position() as usize - pdh_off).is_multiple_of(4) {
            pw.write_u8(0);
        }

        // Cluster 0: 3 non-ref verts ([0,0,0], [50,0,0], [0,50,0])
        let pos0_off = (pw.position() as usize - pdh_off) as u32;
        pw.write_bytes(&[0, 0, 0, 50, 0, 0, 0, 50, 0]);
        // Attributes: Normal(18b) + Tangent(8b) + Color(16b) + UV(8b+8b) = 58 bits -> 8 bytes/vert
        let attr0_off = (pw.position() as usize - pdh_off) as u32;
        let norm_bits: u64 = 255 | (255 << 9);
        for (u, v) in [(0u64, 0u64), (2, 0), (0, 2)] {
            // u=2 > GapStart(1) exercises gap jump!
            let bits = norm_bits | (u << 42) | (v << 50);
            pw.write_bytes(&bits.to_le_bytes());
        }

        // Cluster 1: 2 non-ref verts ([0,0,0], [0,25,0]) since vert 0 is a ref!
        let pos1_off = (pw.position() as usize - pdh_off) as u32;
        pw.write_bytes(&[0, 0, 0, 0, 25, 0]);
        let attr1_off = (pw.position() as usize - pdh_off) as u32;
        for (u, v) in [(0u64, 0u64), (0, 2)] {
            let bits = norm_bits | (u << 42) | (v << 50);
            pw.write_bytes(&bits.to_le_bytes());
        }

        pw.patch_bytes(pdh_pos + 24, &strip_off.to_le_bytes());
        pw.patch_bytes(pdh_pos + 28, &vrb_off.to_le_bytes());

        // ClusterDiskHeader 0 & 1
        let cdhs = [
            (idx0_off, pcm_off, vrd_off, pos0_off, attr0_off, 0u32),
            (idx1_off, pcm_off, vrd_off, pos1_off, attr1_off, 1u32),
        ];
        for (ci, &(io, po, vo, poso, attro, nrefs)) in cdhs.iter().enumerate() {
            let b = cdh_pos + ci as u64 * 32;
            pw.patch_bytes(b, &io.to_le_bytes());
            pw.patch_bytes(b + 4, &po.to_le_bytes());
            pw.patch_bytes(b + 8, &vo.to_le_bytes());
            pw.patch_bytes(b + 12, &poso.to_le_bytes());
            pw.patch_bytes(b + 16, &attro.to_le_bytes());
            pw.patch_bytes(b + 20, &nrefs.to_le_bytes());
        }

        // SOA FPackedCluster[2] (stride = 16)
        let stride = 16usize;
        for (ci, edge_len) in [2.0f32, -1.0f32].iter().enumerate() {
            let row = |r: usize| (clus_off + 16 * ci + r * (16 + stride)) as u64;
            pw.patch_bytes(row(0), &3u32.to_le_bytes());
            pw.patch_bytes(row(0) + 4, &1u32.to_le_bytes());
            let cbits = 4u32 | (4u32 << 4) | (4u32 << 8) | (4u32 << 12);
            pw.patch_bytes(row(0) + 12, &cbits.to_le_bytes());
            // Row 1 (5.3): NormalPrecision=9, TangentPrecision=7
            let p_packed = 5u32
                | (8u32 << 4)
                | (8u32 << 9)
                | (8u32 << 14)
                | (8u32 << 19)
                | (9u32 << 24)
                | (7u32 << 28);
            pw.patch_bytes(row(1) + 12, &p_packed.to_le_bytes());
            pw.patch_bytes(row(3) + 14, &f32_to_f16_bits(*edge_len).to_le_bytes());
            // Row 5 (5.3): BitsPerAttribute=58, bHasTangents=1(22), NumUVs=1(23), ColorMode=1(26)
            pw.patch_bytes(row(5), &(58u32 << 22).to_le_bytes());
            let a1 = (dec_offs[ci] & 0x3F_FFFF) | (1u32 << 22) | (1u32 << 23) | (1u32 << 26);
            pw.patch_bytes(row(5) + 4, &a1.to_le_bytes());
            pw.patch_bytes(row(5) + 8, &0x88u32.to_le_bytes());
        }
        pw.into_bytes()
    };

    let wrap_ue53 = |root_page: &[u8]| -> (Package, Vec<u8>) {
        let mut pkg = make_pkg(
            522,
            1010,
            0x8000_0000,
            vec!["None"],
            vec![],
            vec![("SM_Nanite53", -1)],
        );
        let mut w = BinaryWriter::new();
        write_fname(&mut w, 0);
        w.write_i32(0);
        w.write_bytes(&[1, 0]);
        w.write_bool32(true);
        w.write_i32(0);
        w.write_i32(0);
        w.write_bytes(&[0u8; 16]);
        w.write_i32(0);
        w.write_i32(0);
        w.write_u8(0);
        w.write_bytes(&[0, 0]);
        w.write_u32(1);
        w.write_u32(1 << 5);
        w.write_i32(0);
        w.write_u32(0);
        w.write_i64(0);
        w.write_i32(root_page.len() as i32);
        w.write_bytes(root_page);
        w.write_i32(1);
        w.write_u32(0);
        w.write_u32(root_page.len() as u32);
        w.write_u32(root_page.len() as u32);
        w.write_u32(0);
        w.write_u16(0);
        w.write_u8(0);
        w.write_u8(0);
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(1);
        w.write_i32(0);
        w.write_i32(9);
        w.write_u32(1);
        w.write_u32(3);
        w.write_u16(1);
        w.write_u16(1);
        w.write_u32(2);
        let data = w.into_bytes();
        pkg.exports[0].serial_size = data.len() as i64;
        (pkg, data)
    };

    // 1. Gap jump + vertex ref: vert 0 of Cluster 1 resolves to Cluster 0 vert 1 ([50,0,0]), UV = (2 + 2) * 0.5 = 2.0!
    let page_gap = build_ue53_page(2, 0);
    let (pkg, data) = wrap_ue53(&page_gap);
    let mesh = read_static_mesh(&pkg, &pkg.exports[0], &data, None).unwrap();
    assert_eq!(mesh.vertices.len(), 3);
    assert_eq!(mesh.vertices[0].position, [50.0, 0.0, 0.0]);
    assert!(
        (mesh.vertices[0].uv[0] - 2.0).abs() < 1e-5,
        "got {:?}",
        mesh.vertices[0].uv
    );
    assert_eq!(mesh.vertices[2].position, [0.0, 25.0, 0.0]);
    assert_valid_static_mesh(&mesh, "nanite_ue53_vertex_refs_and_gap");

    // 2. Wrapping overflow test (gap_length = u32::MAX, min = i32::MAX) must NOT panic in debug builds
    let page_wrap = build_ue53_page(u32::MAX, i32::MAX);
    let (pkg_wrap, data_wrap) = wrap_ue53(&page_wrap);
    let mesh_wrap = read_static_mesh(&pkg_wrap, &pkg_wrap.exports[0], &data_wrap, None).unwrap();
    assert_eq!(mesh_wrap.vertices.len(), 3);
    assert_valid_static_mesh(&mesh_wrap, "nanite_ue53_uv_wrapping_add");
}

#[test]
fn nanite_overlapping_pages_and_dependency_fanout_rejected_cleanly() {
    let page = build_synth_nanite_page_54(
        &[SynthLmhClusterSpec {
            verts: &[
                ([0, 0, 0], [0.0, 0.0]),
                ([10, 0, 0], [1.0, 0.0]),
                ([0, 10, 0], [0.0, 1.0]),
            ],
            ref_verts: &[],
            page_cluster_map: &[],
            tris: &[([0, 1, 2], 0)],
            edge_length: -1.0,
            use_slow_materials: false,
        }],
        false,
    );

    let build_multi_page =
        |states: &[(u32, u32, u32, u16)], dep_len: usize| -> (Package, Vec<u8>) {
            let mut pkg = make_pkg(
                522,
                1012,
                0x8000_0000,
                vec!["None"],
                vec![],
                vec![("SM_NaniteCrafted", -1)],
            );
            let mut w = BinaryWriter::new();
            w.write_u8(0); // EClassSerializationControlExtension
            write_fname(&mut w, 0); // None properties
            w.write_i32(0); // ObjectGuid (none)
            w.write_bytes(&[1, 0]); // FStripDataFlags
            w.write_bool32(true); // bCooked
            w.write_i32(0); // BodySetup
            w.write_i32(0); // NavCollision
            w.write_bytes(&[0u8; 16]); // LightingGuid
            w.write_i32(0); // Sockets = 0
            w.write_i32(0); // LODResources = 0
            w.write_u8(0); // NumInlinedLODs
            w.write_bytes(&[0, 0]); // Nanite StripFlags
            w.write_u32(1); // ResourceFlags
            w.write_u32(1 << 5); // StreamablePages UNUSED
            w.write_i32(0);
            w.write_u32(0);
            w.write_i64(0);
            w.write_i32(page.len() as i32); // RootData
            w.write_bytes(&page);
            w.write_i32(states.len() as i32);
            for &(off, sz, deps_start, deps_num) in states {
                w.write_u32(off);
                w.write_u32(sz);
                w.write_u32(sz);
                w.write_u32(deps_start);
                w.write_u16(deps_num);
                w.write_u8(0);
                w.write_u8(0);
            }
            w.write_i32(0); // HierarchyNodes
            w.write_i32(0); // HierarchyRootOffsets
            w.write_i32(dep_len as i32);
            for _ in 0..dep_len {
                w.write_u32(0);
            }
            w.write_i32(0); // ImposterAtlas
            w.write_i32(states.len() as i32); // NumRootPages
            w.write_i32(0); // PositionPrecision
            w.write_i32(9); // NormalPrecision
            w.write_u32(1); // NumInputTriangles
            w.write_u32(3); // NumInputVertices
            w.write_u16(1); // NumInputMeshes
            w.write_u16(1); // NumInputTexCoords
            w.write_u32(1); // NumClusters
            let data = w.into_bytes();
            pkg.exports[0].serial_size = data.len() as i64;
            (pkg, data)
        };

    // 1. Two root page entries aliasing the exact same non-empty byte slice must fail cleanly.
    let len = page.len() as u32;
    let (pkg_ov, data_ov) = build_multi_page(&[(0, len, 0, 0), (0, len, 0, 0)], 0);
    let err_ov = read_static_mesh(&pkg_ov, &pkg_ov.exports[0], &data_ov, None).unwrap_err();
    assert!(
        matches!(err_ov, ParseError::InvalidData { ref message, .. } if message.contains("overlap")),
        "expected overlap InvalidData, got {err_ov:?}"
    );

    // 2. High-fanout dependency list shared across many pages must fail cleanly before O(P * D) hang.
    let fanout_states = vec![(0u32, 0u32, 0u32, 50_000u16); 100];
    let (pkg_dep, data_dep) = build_multi_page(&fanout_states, 50_000);
    let err_dep = read_static_mesh(&pkg_dep, &pkg_dep.exports[0], &data_dep, None).unwrap_err();
    assert!(
        matches!(err_dep, ParseError::InvalidData { ref message, .. } if message.contains("dependency edges")),
        "expected dependency fanout InvalidData, got {err_dep:?}"
    );
}
