// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! ActorX `.psk` skeletal mesh export: the format UnrealEd (UE2/UE3), UDK,
//! `ucc` `#exec MESH MODELIMPORT` and the Blender PSK add-on all import.
//!
//! Layout follows UEViewer `Exporters/ExportPsk.cpp` / `Psk.h`: chunks
//! `ACTRHEAD`, `PNTS0000`, `VTXW0000`, `FACE0000` (or `FACE3200` above 65536
//! wedges), `MATT0000`, `REFSKELT`, `RAWWEIGHTS`, each a 32-byte header
//! (20-byte id, type flag, element size, element count) plus packed elements.
//!
//! PSK mirrors Y for positions and swaps the first two face corners. Bone
//! rotations first recover Unreal's legacy child orientation from Standard IR,
//! then apply the ActorX Y/W sign change.

use std::collections::{HashMap, HashSet};

use crate::assets::psk::MAX_CHUNK_ITEMS;
use crate::error::{ParseError, Result};
use crate::ir::IrSkeletalMesh;

const PSK_VERSION: u32 = 20100422;

/// A wedge's position bits and (bone, weight bits) list: wedges with equal keys share a point.
type PointKey = ([u32; 3], Vec<(u32, u32)>);

pub(crate) fn chunk(out: &mut Vec<u8>, id: &str, size: usize, count: usize) {
    let mut name = [0u8; 20];
    name[..id.len()].copy_from_slice(id.as_bytes());
    out.extend_from_slice(&name);
    out.extend_from_slice(&PSK_VERSION.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&(count as i32).to_le_bytes());
}

fn encoded_name(name: &str, capacity: usize) -> &str {
    let mut end = name.len().min(capacity);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

pub(crate) fn fixed_name(out: &mut Vec<u8>, name: &str) {
    write_encoded_name(out, encoded_name(name, 63));
}

fn write_encoded_name(out: &mut Vec<u8>, name: &str) {
    let mut buf = [0u8; 64];
    let bytes = name.as_bytes();
    buf[..bytes.len()].copy_from_slice(bytes);
    out.extend_from_slice(&buf);
}

pub(super) fn validate_names<'a>(
    kind: &str,
    names: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    validate_encoded_names(kind, names, |name| encoded_name(name, 63).trim())
}

fn validate_encoded_names<'a>(
    kind: &str,
    names: impl IntoIterator<Item = &'a str>,
    encode: impl Fn(&'a str) -> &'a str,
) -> Result<()> {
    let mut originals = HashMap::new();
    for name in names {
        if name.contains('\0') {
            return Err(ParseError::Unsupported(format!(
                "ActorX {kind} name {name:?} contains a NUL"
            )));
        }
        let encoded = encode(name).to_ascii_lowercase();
        if let Some(other) = originals
            .insert(encoded, name)
            .filter(|&other| other != name)
        {
            return Err(ParseError::Unsupported(format!(
                "ActorX {kind} names {other:?} and {name:?} have the same stored name"
            )));
        }
    }
    Ok(())
}

/// Restore legacy child rotations (keyed on bone index `i > 0`) and apply the ActorX mirror for PSK and PSA.
pub(super) fn actorx_rotation(q: [f32; 4], bone_index: usize) -> [f32; 4] {
    if bone_index == 0 {
        [q[0], -q[1], q[2], -q[3]]
    } else {
        [-q[0], q[1], -q[2], -q[3]]
    }
}

pub(crate) fn f32s(out: &mut Vec<u8>, v: &[f32]) {
    for x in v {
        out.extend_from_slice(&x.to_le_bytes());
    }
}

/// Write `mesh` as a `.psk`. `material_names[i]` names slot `i` (UnrealEd
/// matches it to a texture on import); missing names become `material_<i>`.
pub fn export_psk(mesh: &IrSkeletalMesh, material_names: &[String]) -> Result<Vec<u8>> {
    export_mesh(mesh, material_names, false)
}

/// Rewrite an ActorX mesh while preserving its material-to-texture slot mapping.
pub fn export_psk_preserving_texture_indices(
    mesh: &IrSkeletalMesh,
    material_names: &[String],
) -> Result<Vec<u8>> {
    export_mesh(mesh, material_names, true)
}

fn triangle_key([a, b, c]: [u32; 3]) -> [u32; 3] {
    [a, b, c].min([b, c, a]).min([c, a, b])
}

fn export_mesh(
    mesh: &IrSkeletalMesh,
    material_names: &[String],
    preserve_texture_indices: bool,
) -> Result<Vec<u8>> {
    let invalid = |message: &str| ParseError::InvalidData {
        offset: 0,
        message: format!("{}: {message}", mesh.name),
    };
    let skeleton = &mesh.skeleton;
    if skeleton.bones.is_empty() {
        return Err(ParseError::Unsupported(format!(
            "{}: PSK needs at least one bone",
            mesh.name
        )));
    }

    let (triangles, tail) = mesh.indices.as_chunks::<3>();
    if !tail.is_empty() {
        return Err(invalid("PSK index buffer ends with an incomplete triangle"));
    }
    if [mesh.vertices.len(), triangles.len(), skeleton.bones.len()]
        .into_iter()
        .any(|count| count > MAX_CHUNK_ITEMS)
    {
        return Err(invalid("PSK exceeds the ActorX chunk item limit"));
    }

    let material_table_len = mesh.materials.len();
    let mut slot_count = material_table_len.max(1);
    let mut tri_slots = vec![None; triangles.len()];
    for s in &mesh.sections {
        let slot = u8::try_from(s.material_index)
            .map_err(|_| invalid("PSK section material slot is outside 0..=255"))?;
        if material_table_len != 0 && usize::from(slot) >= material_table_len {
            return Err(invalid("PSK section references a missing material slot"));
        }
        if !s.first_index.is_multiple_of(3) || !s.index_count.is_multiple_of(3) {
            return Err(invalid(
                "PSK section range does not align with whole triangles",
            ));
        }
        let first = (s.first_index / 3) as usize;
        let count = (s.index_count / 3) as usize;
        let slots = tri_slots
            .get_mut(first..)
            .and_then(|tail| tail.get_mut(..count))
            .ok_or_else(|| invalid("PSK section range exceeds the index buffer"))?;
        for tri_slot in slots {
            if tri_slot.replace(slot).is_some() {
                return Err(invalid("PSK sections overlap"));
            }
        }
        slot_count = slot_count.max(usize::from(slot) + 1);
    }
    if !mesh.sections.is_empty() && tri_slots.contains(&None) {
        return Err(invalid(
            "PSK sections leave triangles without a material slot",
        ));
    }
    if slot_count > 256 {
        return Err(invalid("PSK supports at most 256 material slots"));
    }
    let name_capacity = if preserve_texture_indices { 64 } else { 63 };
    let stored_key = |name: &str| {
        encoded_name(name, name_capacity)
            .trim()
            .to_ascii_lowercase()
    };
    let mut used_names: HashSet<_> = material_names
        .iter()
        .take(slot_count)
        .filter(|name| !name.is_empty())
        .map(|name| stored_key(name))
        .collect();
    let names: Vec<_> = (0..slot_count)
        .map(|i| {
            if let Some(name) = material_names.get(i).filter(|n| !n.is_empty()) {
                return name.clone();
            }
            let stem = format!("material_{i}");
            let mut name = stem.clone();
            let mut suffix = 1;
            while !used_names.insert(stored_key(&name)) {
                name = format!("{stem}_{suffix}");
                suffix += 1;
            }
            name
        })
        .collect();
    let encoded_names = names.iter().map(String::as_str);
    if preserve_texture_indices {
        validate_encoded_names("material", encoded_names, |name| {
            encoded_name(name, name_capacity)
        })?;
    } else {
        validate_names("material", encoded_names)?;
    }
    validate_names("bone", skeleton.bones.iter().map(|bone| bone.name.as_str()))?;

    // Keep the original wedge for the first material and append a copy for
    // each other material using it. Copies share the original point and UV.
    let mut wedges: Vec<_> = (0..mesh.vertices.len()).map(|w| (w, None)).collect();
    let mut split_wedges = HashMap::new();
    let mut faces = Vec::with_capacity(triangles.len());
    for (tri, slot) in triangles.iter().zip(tri_slots) {
        let slot = slot.unwrap_or_default();
        let mut face = [0u32; 3];
        for (&w, corner) in tri.iter().zip(&mut face) {
            let source = w as usize;
            if source >= mesh.vertices.len() {
                return Err(invalid(&format!(
                    "PSK index {w} past {} vertices",
                    mesh.vertices.len()
                )));
            }
            let first_slot = wedges[source].1.get_or_insert(slot);
            *corner = if *first_slot == slot {
                w
            } else if let Some(&copy) = split_wedges.get(&(w, slot)) {
                copy
            } else {
                if wedges.len() == MAX_CHUNK_ITEMS {
                    return Err(invalid("PSK wedges exceed the ActorX chunk item limit"));
                }
                let copy = wedges.len() as u32;
                wedges.push((source, Some(slot)));
                split_wedges.insert((w, slot), copy);
                copy
            };
        }
        faces.push((face, slot));
    }

    // Weld wedges into points: same position and same skin weights. Keeping
    // the weights in the key stops coincident points on different bones
    // (a lip and a chin) from being merged, as UEViewer does.
    let mut point_of: HashMap<PointKey, usize> = HashMap::new();
    let mut points: Vec<usize> = Vec::new(); // first wedge of each point
    let mut wedge_point = Vec::with_capacity(mesh.vertices.len());
    for (i, v) in mesh.vertices.iter().enumerate() {
        for influence in &v.influences {
            if influence.bone as usize >= skeleton.bones.len() {
                return Err(invalid("PSK weight references a missing bone"));
            }
            if !influence.weight.is_finite() || influence.weight < 0.0 {
                return Err(invalid("PSK weight must be finite and nonnegative"));
            }
        }
        let key = (
            v.position.map(f32::to_bits),
            v.influences
                .iter()
                .map(|f| (f.bone, f.weight.to_bits()))
                .collect(),
        );
        let p = *point_of.entry(key).or_insert_with(|| {
            points.push(i);
            points.len() - 1
        });
        wedge_point.push(p);
    }

    let influences = points.iter().try_fold(0usize, |total, &w| {
        total
            .checked_add(mesh.vertices[w].influences.len())
            .filter(|&count| count <= MAX_CHUNK_ITEMS)
            .ok_or_else(|| invalid("PSK weights exceed the ActorX chunk item limit"))
    })?;

    let mut out = Vec::new();
    chunk(&mut out, "ACTRHEAD", 0, 0);

    chunk(&mut out, "PNTS0000", 12, points.len());
    for &w in &points {
        let p = mesh.vertices[w].position;
        f32s(&mut out, &[p[0], -p[1], p[2]]);
    }

    chunk(&mut out, "VTXW0000", 16, wedges.len());
    for &(source, slot) in &wedges {
        out.extend_from_slice(&(wedge_point[source] as i32).to_le_bytes());
        f32s(&mut out, &mesh.vertices[source].uv);
        out.push(slot.unwrap_or_default());
        out.extend_from_slice(&[0, 0, 0]); // Reserved + Pad
    }

    let wide = wedges.len() > 65_536;
    chunk(
        &mut out,
        if wide { "FACE3200" } else { "FACE0000" },
        if wide { 18 } else { 12 },
        faces.len(),
    );
    let original_faces = &mesh.actorx_faces;
    let vertices_match = |tri: &[u32; 3]| {
        // A caller may supply newly authored masks without an imported layout.
        mesh.actorx_vertex_layout.is_empty()
            || tri.iter().all(|&index| {
                let index = index as usize;
                mesh.actorx_vertex_layout
                    .get(index)
                    .zip(mesh.vertices.get(index))
                    .is_some_and(|(original, current)| *original == current.actorx_wedge_key())
            })
    };
    let keep_smoothing_groups = original_faces.len() == triangles.len()
        && original_faces
            .iter()
            .zip(triangles)
            .all(|((original, _), tri)| original == tri && vertices_match(tri));
    let mut smoothing_by_triangle = HashMap::new();
    if !keep_smoothing_groups {
        // Duplicate triangles with conflicting masks cannot be matched by their indices.
        for &(tri, mask) in original_faces {
            if !vertices_match(&tri) {
                continue;
            }
            smoothing_by_triangle
                .entry(triangle_key(tri))
                .and_modify(|saved| {
                    if *saved != Some(mask) {
                        *saved = None;
                    }
                })
                .or_insert(Some(mask));
        }
    }
    for (i, (tri, slot)) in faces.into_iter().enumerate() {
        for w in [tri[1], tri[0], tri[2]] {
            if wide {
                out.extend_from_slice(&w.to_le_bytes());
            } else {
                out.extend_from_slice(&(w as u16).to_le_bytes());
            }
        }
        out.push(slot);
        out.push(0); // AuxMatIndex
        let smoothing_groups = if keep_smoothing_groups {
            original_faces[i].1
        } else {
            smoothing_by_triangle
                .get(&triangle_key(triangles[i]))
                .copied()
                .flatten()
                .unwrap_or(1)
        };
        out.extend_from_slice(&smoothing_groups.to_le_bytes());
    }

    chunk(&mut out, "MATT0000", 88, slot_count);
    for (i, name) in names.iter().enumerate() {
        write_encoded_name(&mut out, encoded_name(name, name_capacity));
        let material = mesh.materials.get(i);
        let texture_index = if preserve_texture_indices {
            material.map_or(i as i32, |m| m.skin_index)
        } else {
            i as i32
        };
        out.extend_from_slice(&texture_index.to_le_bytes());
        let poly_flags = material.map_or(0, |m| m.poly_flags);
        out.extend_from_slice(&poly_flags.to_le_bytes());
        out.extend_from_slice(&[0u8; 16]); // AuxMaterial, AuxFlags, LodBias, LodStyle
    }

    let children = skeleton.child_indices();
    chunk(&mut out, "REFSKELT", 120, skeleton.bones.len());
    for (i, b) in skeleton.bones.iter().enumerate() {
        fixed_name(&mut out, &b.name);
        out.extend_from_slice(&0u32.to_le_bytes()); // Flags
        out.extend_from_slice(&(children[i].len() as i32).to_le_bytes());
        out.extend_from_slice(&b.parent.max(0).to_le_bytes());
        let t = b.bind_translation;
        f32s(&mut out, &actorx_rotation(b.bind_rotation, i));
        f32s(&mut out, &[t[0], -t[1], t[2]]);
        f32s(&mut out, &[0.0, 0.0, 0.0, 0.0]); // Length, Size
    }

    chunk(&mut out, "RAWWEIGHTS", 12, influences);
    for (p, &w) in points.iter().enumerate() {
        for inf in &mesh.vertices[w].influences {
            out.extend_from_slice(&inf.weight.to_le_bytes());
            out.extend_from_slice(&(p as i32).to_le_bytes());
            out.extend_from_slice(&(inf.bone as i32).to_le_bytes());
        }
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ir::{IrBone, IrInfluence, IrMeshMaterial, IrMeshSection, IrVertex};

    /// Minimal PSK reader for tests: chunk id -> (element size, count, bytes).
    pub(crate) fn read_chunks(data: &[u8]) -> Vec<(String, i32, i32, Vec<u8>)> {
        let mut out = Vec::new();
        let mut at = 0;
        while at + 32 <= data.len() {
            let id = String::from_utf8_lossy(&data[at..at + 20])
                .trim_end_matches('\0')
                .to_string();
            let size = i32::from_le_bytes(data[at + 24..at + 28].try_into().unwrap());
            let count = i32::from_le_bytes(data[at + 28..at + 32].try_into().unwrap());
            let len = (size * count) as usize;
            out.push((id, size, count, data[at + 32..at + 32 + len].to_vec()));
            at += 32 + len;
        }
        out
    }

    fn mesh_with_shared_wedge() -> IrSkeletalMesh {
        let mut mesh = IrSkeletalMesh::new("Shared");
        mesh.skeleton.add_bone(IrBone::new("root", -1));
        for i in 0..5 {
            mesh.add_vertex(IrVertex::new([i as f32, 0.0, 0.0], [0.5, 0.25]));
        }
        mesh.indices = vec![0, 1, 2, 0, 3, 4];
        mesh.sections = vec![
            IrMeshSection {
                material_index: 0,
                first_index: 0,
                index_count: 3,
            },
            IrMeshSection {
                material_index: 1,
                first_index: 3,
                index_count: 3,
            },
        ];
        mesh.materials = vec![IrMeshMaterial::default(); 2];
        mesh
    }

    #[test]
    fn supplied_names_label_slots_without_defining_the_material_table() {
        let mut mesh = mesh_with_shared_wedge();
        mesh.materials.clear();
        let bytes = export_psk(&mesh, &["Body".into()]).unwrap();
        let info = crate::assets::psk::inspect_psk(&bytes).unwrap();
        assert_eq!(info.materials, ["Body", "material_1"]);

        mesh.materials.push(IrMeshMaterial::default());
        let err = export_psk(&mesh, &["Body".into(), "Trim".into()]).unwrap_err();
        assert!(err.to_string().contains("missing material slot"), "{err}");
    }

    #[test]
    fn fallback_material_names_avoid_supplied_names_case_insensitively() {
        let mut mesh = mesh_with_shared_wedge();
        mesh.materials.push(IrMeshMaterial::default());
        let names = ["Material_1".into(), String::new(), "MATERIAL_1_1".into()];
        let bytes = export_psk(&mesh, &names).unwrap();
        let info = crate::assets::psk::inspect_psk(&bytes).unwrap();
        assert_eq!(
            info.materials,
            ["Material_1", "material_1_2", "MATERIAL_1_1"]
        );

        let bytes = export_psk(&mesh, &["Shared".into(), "Shared".into()]).unwrap();
        let info = crate::assets::psk::inspect_psk(&bytes).unwrap();
        assert_eq!(info.materials, ["Shared", "Shared", "material_2"]);
    }

    #[test]
    fn splits_shared_wedge_and_picks_face_format_after_splitting() {
        for (vertices, expected_face_id, width) in [
            (5, "FACE0000", 2),
            (65_534, "FACE0000", 2),
            (65_535, "FACE0000", 2),
            (65_536, "FACE3200", 4),
        ] {
            let mut mesh = mesh_with_shared_wedge();
            mesh.vertices.resize(vertices, mesh.vertices[4].clone());
            let bytes = export_psk(&mesh, &[]).unwrap();
            let back = crate::assets::psk::read_psk("Shared", &bytes).unwrap();
            assert_eq!(back.vertices.len(), vertices + 1);
            assert_eq!(back.indices, [0, 1, 2, vertices as u32, 3, 4]);
            let chunks = read_chunks(&bytes);
            assert_eq!((chunks[1].2, chunks[2].2), (5, vertices as i32 + 1));
            let wedges = &chunks[2].3;
            let copy = &wedges[vertices * 16..];
            assert_eq!(&copy[..12], &wedges[..12]);
            assert_eq!((wedges[12], copy[12]), (0, 1));

            let (id, stride, _, faces) = &chunks[3];
            assert_eq!(id, expected_face_id);
            for (face, (expected, slot)) in faces
                .chunks_exact(*stride as usize)
                .zip([([1, 0, 2], 0), ([3, vertices as u32, 4], 1)])
            {
                for (bytes, want) in face[..3 * width].chunks_exact(width).zip(expected) {
                    assert_eq!(bytes, &want.to_le_bytes()[..width]);
                }
                assert_eq!(face[3 * width], slot);
            }
        }
    }

    fn read_smoothing_masks(mesh: &IrSkeletalMesh) -> Vec<u32> {
        let chunks = read_chunks(&export_psk(mesh, &[]).unwrap());
        assert_eq!(chunks[3].0, "FACE0000");
        chunks[3]
            .3
            .as_chunks::<12>()
            .0
            .iter()
            .map(|face| u32::from_le_bytes(face[8..12].try_into().unwrap()))
            .collect()
    }

    #[test]
    fn smoothing_groups_follow_triangles_through_material_sorting() {
        let mut mesh = mesh_with_shared_wedge();
        mesh.sections[0].material_index = 1;
        mesh.sections[1].material_index = 0;
        let mut authored = Vec::new();
        for (id, stride, count, mut records) in read_chunks(&export_psk(&mesh, &[]).unwrap()) {
            if id == "FACE0000" {
                records[8..12].copy_from_slice(&1u32.to_le_bytes());
                records[20..24].copy_from_slice(&2u32.to_le_bytes());
            }
            chunk(&mut authored, &id, stride as usize, count as usize);
            authored.extend(records);
        }
        let mut mesh = crate::assets::psk::read_psk("Shared", &authored).unwrap();
        assert_eq!(mesh.sections[0].material_index, 0);
        assert_eq!(mesh.sections[1].material_index, 1);

        assert_eq!(read_smoothing_masks(&mesh), [2, 1]);
        mesh.indices.swap(1, 4);
        assert_eq!(read_smoothing_masks(&mesh), [1, 1]);
    }

    #[test]
    fn smoothing_groups_follow_surviving_triangles_after_edits() {
        let mut mesh = mesh_with_shared_wedge();
        mesh.actorx_faces = vec![([0, 1, 2], 2), ([0, 3, 4], 4)];
        let mut added = mesh.clone();
        added.indices.extend([1, 2, 4]);
        added.sections[1].index_count = 6;
        assert_eq!(read_smoothing_masks(&added), [2, 4, 1]);

        let mut removed = mesh.clone();
        removed.indices.drain(..3);
        removed.sections.remove(0);
        removed.sections[0].first_index = 0;
        assert_eq!(read_smoothing_masks(&removed), [4]);

        mesh.indices.rotate_left(3);
        assert_eq!(read_smoothing_masks(&mesh), [4, 2]);

        mesh.indices = vec![1, 2, 0, 0, 4, 3];
        assert_eq!(read_smoothing_masks(&mesh), [2, 1]);
    }

    #[test]
    fn smoothing_masks_do_not_follow_reused_indices_after_compaction() {
        let mut original = IrSkeletalMesh::new("Compacted");
        original.skeleton.add_bone(IrBone::new("root", -1));
        for x in [0.0, 3.0, 6.0] {
            for (position, uv) in [
                ([x, 0.0, 0.0], [0.0, 0.0]),
                ([x + 1.0, 0.0, 0.0], [1.0, 0.0]),
                ([x, 1.0, 0.0], [0.0, 1.0]),
            ] {
                original.add_vertex(IrVertex::new(position, uv));
            }
        }
        original.indices.extend(0..9);
        original.actorx_faces = vec![([0, 1, 2], 2), ([3, 4, 5], 4), ([6, 7, 8], 8)];
        let bytes = export_psk(&original, &[]).unwrap();
        let mut imported = crate::assets::psk::read_psk("Compacted", &bytes).unwrap();
        imported.vertices[0]
            .influences
            .push(crate::ir::mesh::IrInfluence {
                bone: 0,
                weight: 1.0,
            });
        assert_eq!(read_smoothing_masks(&imported), [2, 4, 8]);

        imported.vertices.drain(3..6);
        imported.indices.truncate(6);
        imported.sections[0].index_count = 6;
        assert_eq!(read_smoothing_masks(&imported), [2, 1]);
    }

    #[test]
    fn conflicting_duplicate_triangles_keep_masks_only_when_topology_matches() {
        let mut mesh = mesh_with_shared_wedge();
        mesh.actorx_faces = vec![([0, 1, 2], 2), ([0, 3, 4], 4), ([1, 2, 0], 8)];
        mesh.indices.extend([1, 2, 0]);
        mesh.sections[1].index_count = 6;
        assert_eq!(read_smoothing_masks(&mesh), [2, 4, 8]);

        mesh.indices.truncate(6);
        mesh.sections[1].index_count = 3;
        assert_eq!(read_smoothing_masks(&mesh), [1, 4]);
    }

    #[test]
    fn preserves_shared_texture_indices_when_rewriting_actorx() {
        let mut mesh = mesh_with_shared_wedge();
        mesh.materials[0].skin_index = 3;
        mesh.materials[1].skin_index = 3;
        mesh.materials[1].poly_flags = 2;
        let names = ["Skin".into(), "Skin".into()];
        let rewritten = export_psk_preserving_texture_indices(&mesh, &names).unwrap();
        let imported = crate::assets::psk::read_psk("Shared", &rewritten).unwrap();
        assert_eq!(imported.materials, mesh.materials);
        let regenerated = export_psk(&mesh, &names).unwrap();
        let imported = crate::assets::psk::read_psk("Shared", &regenerated).unwrap();
        assert_eq!(imported.materials[0].skin_index, 0);
        assert_eq!(imported.materials[1].skin_index, 1);
    }

    #[test]
    fn rejects_incomplete_triangles_and_invalid_sections() {
        let mesh = mesh_with_shared_wedge();
        let mut bad = mesh.clone();
        bad.indices.push(0);
        assert!(export_psk(&bad, &[]).is_err());
        bad = mesh.clone();
        bad.indices[0] = 5;
        assert!(export_psk(&bad, &[]).is_err());

        for (first_index, index_count, material_index) in [
            (2, 3, 1),        // unaligned start
            (3, 4, 1),        // partial triangle
            (3, 6, 1),        // out of bounds
            (0, 3, 1),        // overlaps the first section
            (3, 0, 1),        // leaves the second face uncovered
            (3, 3, -1),       // negative slot
            (3, 3, 256),      // slot too large for FACE
            (3, 3, 2),        // outside the material table
            (u32::MAX, 3, 1), // no wrapping first index
        ] {
            let mut bad = mesh.clone();
            bad.sections[1] = IrMeshSection {
                first_index,
                index_count,
                material_index,
            };
            assert!(export_psk(&bad, &[]).is_err(), "{:?}", bad.sections[1]);
        }
    }

    #[test]
    fn rejects_case_folded_material_name_collisions_and_embedded_nul() {
        let mesh = mesh_with_shared_wedge();
        let err = export_psk(&mesh, &["Skin".into(), "skin".into()]).unwrap_err();
        assert!(err.to_string().contains("same stored name"), "{err}");
        let err = export_psk(&mesh, &["Skin\0Suffix".into()]).unwrap_err();
        assert!(err.to_string().contains("contains a NUL"), "{err}");
    }

    #[test]
    fn rejects_material_names_that_collide_at_the_utf8_boundary() {
        let prefix = "a".repeat(62);
        let mesh = mesh_with_shared_wedge();
        let first = format!("{prefix}é");
        let second = format!("{prefix}ó");
        assert!(export_psk(&mesh, &[first.clone(), second]).is_err());

        let chunks = read_chunks(&export_psk(&mesh, &[first.clone(), first]).unwrap());
        let name = &chunks[4].3[..64];
        assert_eq!(&name[..62], prefix.as_bytes());
        assert_eq!(&name[62..], &[0, 0]);
    }

    #[test]
    fn invalid_psk_weights_fail_before_writing_unreadable_skin_data() {
        let mut mesh = mesh_with_shared_wedge();
        for (bone, weight) in [
            (1, 1.0),
            (u32::MAX, 1.0),
            (0, f32::NAN),
            (0, -1.0),
            (0, f32::INFINITY),
        ] {
            mesh.vertices[0].influences = vec![IrInfluence { bone, weight }];
            assert!(
                export_psk(&mesh, &[]).is_err(),
                "bone {bone}, weight {weight}"
            );
        }
    }

    #[test]
    fn writes_chunks_and_welds_shared_points() {
        let mut m = IrSkeletalMesh::new("m");
        m.skeleton.add_bone(IrBone::new("root", -1));
        let mut b = IrBone::new("child", 0);
        b.bind_translation = [1.0, 2.0, 3.0];
        b.bind_rotation = [0.1, 0.2, 0.3, 0.9];
        m.skeleton.add_bone(b);
        // Two wedges at the same point (UV seam) + two more.
        for (p, uv) in [
            ([0.0, 1.0, 0.0], [0.0, 0.0]),
            ([0.0, 1.0, 0.0], [0.5, 0.0]),
            ([1.0, 0.0, 0.0], [1.0, 0.0]),
            ([0.0, 0.0, 1.0], [0.0, 1.0]),
        ] {
            let mut v = IrVertex::new(p, uv);
            v.influences.push(IrInfluence {
                bone: 1,
                weight: 1.0,
            });
            m.add_vertex(v);
        }
        m.indices = vec![0, 2, 3, 1, 3, 2];
        m.sections = vec![
            IrMeshSection {
                material_index: 0,
                first_index: 0,
                index_count: 3,
            },
            IrMeshSection {
                material_index: 1,
                first_index: 3,
                index_count: 3,
            },
        ];
        m.materials = vec![IrMeshMaterial::default(); 2];
        let psk = export_psk(&m, &["Body".into()]).unwrap();
        let chunks = read_chunks(&psk);
        let ids: Vec<&str> = chunks.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(
            ids,
            [
                "ACTRHEAD",
                "PNTS0000",
                "VTXW0000",
                "FACE0000",
                "MATT0000",
                "REFSKELT",
                "RAWWEIGHTS"
            ]
        );
        assert_eq!(chunks[1].2, 3, "wedges weld into 3 points");
        assert_eq!(chunks[2].2, 6, "two wedges split at the material boundary");
        let wedges = &chunks[2].3;
        for (original, copy) in [(3, 4), (2, 5)] {
            assert_eq!(
                &wedges[original * 16..original * 16 + 12],
                &wedges[copy * 16..copy * 16 + 12]
            );
            assert_eq!(wedges[copy * 16 + 12], 1);
        }
        assert_eq!(chunks[6].2, 3, "one influence per point");
        // Y is mirrored.
        assert_eq!(&chunks[1].3[4..8], &(-1.0f32).to_le_bytes());
        // Winding swapped: first face is (2, 0, 3); second face is slot 1.
        let face = &chunks[3].3;
        assert_eq!([face[0], face[2], face[4], face[6]], [2, 0, 3, 0]);
        assert_eq!([face[12], face[14], face[16], face[18]], [4, 1, 5, 1]);
        // Material names: given, then generated.
        assert!(chunks[4].3.starts_with(b"Body\0"));
        assert!(chunks[4].3[88..].starts_with(b"material_1\0"));
        // Child of bone 0 has X, Z and W negated.
        let bone1 = &chunks[5].3[120..240];
        assert_eq!(&bone1[72..76], &0i32.to_le_bytes());
        assert_eq!(&bone1[76..80], &(-0.1f32).to_le_bytes());
        assert_eq!(&bone1[80..84], &0.2f32.to_le_bytes());
        assert_eq!(&bone1[84..88], &(-0.3f32).to_le_bytes());
        assert_eq!(&bone1[88..92], &(-0.9f32).to_le_bytes());
        // Root bone: NumChildren 1.
        assert_eq!(&chunks[5].3[68..72], &1i32.to_le_bytes());
    }
}
