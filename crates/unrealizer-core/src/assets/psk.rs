// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! ActorX `.psk` (skeletal mesh) and `.psa` (skeletal animation) importers.
//!
//! Layout mirrors [`crate::export::psk`] and [`crate::export::psa`]
//! (UEViewer `Exporters/ExportPsk.cpp` / `Psk.h`): 32-byte chunk headers
//! (`20`-byte id, `type_flag`, `elem_size`, `elem_count`) followed by packed
//! little-endian records, with Y-axis un-mirroring (`y -> -y` on positions
//! and translations, `qy/qw -> -qy/-qw` on rotations) and CW-to-CCW face
//! corner un-swapping (`[w0, w1, w2]` -> `[w1, w0, w2]`). After un-mirroring,
//! undo the child quaternion conjugation for Standard IR.

use std::collections::{HashMap, HashSet};

use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};
use crate::ir::{
    IrAnimSequence, IrBone, IrBoneTrack, IrInfluence, IrMeshMaterial, IrMeshSection,
    IrSkeletalMesh, IrSkeleton, IrVertex,
};

pub(crate) const MAX_CHUNK_ITEMS: usize = 16_000_000;

/// Summary of an ActorX `.psk` file for `scan` / diagnostics.
#[derive(Debug, Clone)]
pub struct PskSummary {
    pub point_count: usize,
    pub wedge_count: usize,
    pub face_count: usize,
    pub bone_count: usize,
    pub materials: Vec<String>,
}

/// Summary of an ActorX `.psa` file for `scan` / diagnostics.
#[derive(Debug, Clone)]
pub struct PsaSummary {
    pub bone_count: usize,
    pub sequences: Vec<(String, i32, f32)>,
}

struct Chunk<'a> {
    id: String,
    elem_size: usize,
    elem_count: usize,
    data: &'a [u8],
}

fn read_chunks(bytes: &[u8]) -> Result<Vec<Chunk<'_>>> {
    let mut r = BinaryReader::new(bytes);
    let mut chunks = Vec::new();
    while r.remaining() > 0 {
        if r.remaining() < 32 {
            if chunks.is_empty() {
                return Err(ParseError::UnexpectedEof {
                    offset: r.position(),
                    needed: 32,
                    available: r.remaining(),
                });
            }
            break;
        }
        let off = r.position();
        let raw_id = r.read_bytes(20)?;
        let id = read_fixed_name(raw_id);
        let _type_flag = r.read_u32()?;
        let raw_size = r.read_i32()?;
        let raw_count = r.read_i32()?;
        if raw_size < 0 || raw_count < 0 || raw_count as usize > MAX_CHUNK_ITEMS {
            return Err(ParseError::InvalidData {
                offset: off,
                message: format!(
                    "implausible ActorX chunk `{id}` geometry ({raw_count} x {raw_size})"
                ),
            });
        }
        let elem_size = raw_size as usize;
        let elem_count = raw_count as usize;
        let total = elem_size
            .checked_mul(elem_count)
            .ok_or_else(|| ParseError::InvalidData {
                offset: off,
                message: format!("ActorX chunk `{id}` byte length overflows"),
            })?;
        let data = r.read_bytes(total)?;
        chunks.push(Chunk {
            id,
            elem_size,
            elem_count,
            data,
        });
    }
    Ok(chunks)
}

fn fixed_name_bytes(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    &bytes[..end]
}

fn read_fixed_name(bytes: &[u8]) -> String {
    String::from_utf8_lossy(fixed_name_bytes(bytes))
        .trim()
        .to_string()
}

fn find_chunk<'a>(chunks: &'a [Chunk<'a>], id: &str) -> Option<&'a Chunk<'a>> {
    chunks.iter().find(|c| c.id == id)
}

fn read_bones_chunk(chunk: &Chunk<'_>) -> Result<IrSkeleton> {
    if chunk.elem_size < 120 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!(
                "ActorX bone chunk `{}` element size {} < 120",
                chunk.id, chunk.elem_size
            ),
        });
    }
    let mut skel = IrSkeleton::new();
    for i in 0..chunk.elem_count {
        let rec = &chunk.data[i * chunk.elem_size..(i + 1) * chunk.elem_size];
        let mut r = BinaryReader::new(rec);
        let name = read_fixed_name(r.read_bytes(64)?);
        let _flags = r.read_u32()?;
        let _num_children = r.read_i32()?;
        let parent_raw = r.read_i32()?;
        let q = [r.read_f32()?, r.read_f32()?, r.read_f32()?, r.read_f32()?];
        let t = [r.read_f32()?, r.read_f32()?, r.read_f32()?];

        let parent = if i == 0 {
            -1
        } else if parent_raw >= 0 && (parent_raw as usize) < i {
            parent_raw
        } else {
            0
        };

        let mut bone = IrBone::new(name, parent);
        bone.bind_rotation = if parent >= 0 {
            [-q[0], q[1], -q[2], -q[3]]
        } else {
            [q[0], -q[1], q[2], -q[3]]
        };
        bone.bind_translation = [t[0], -t[1], t[2]];
        skel.add_bone(bone);
    }
    Ok(skel)
}

/// Inspect an ActorX `.psk` file without constructing a full mesh.
pub fn inspect_psk(data: &[u8]) -> Result<PskSummary> {
    let chunks = read_chunks(data)?;
    if chunks.first().map(|c| c.id.as_str()) != Some("ACTRHEAD") {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "missing ACTRHEAD header in .psk file".into(),
        });
    }
    let point_count = find_chunk(&chunks, "PNTS0000").map_or(0, |c| c.elem_count);
    let wedge_count = find_chunk(&chunks, "VTXW0000").map_or(0, |c| c.elem_count);
    let face_count = find_chunk(&chunks, "FACE3200")
        .or_else(|| find_chunk(&chunks, "FACE0000"))
        .map_or(0, |c| c.elem_count);
    let bone_count = find_chunk(&chunks, "REFSKELT").map_or(0, |c| c.elem_count);
    let mut materials = Vec::new();
    if let Some(matt) = find_chunk(&chunks, "MATT0000") {
        if matt.elem_size >= 64 {
            for i in 0..matt.elem_count {
                let rec = &matt.data[i * matt.elem_size..];
                materials.push(read_fixed_name(&rec[..64]));
            }
        }
    }
    Ok(PskSummary {
        point_count,
        wedge_count,
        face_count,
        bone_count,
        materials,
    })
}

/// Inspect an ActorX `.psa` animation archive.
pub fn inspect_psa(data: &[u8]) -> Result<PsaSummary> {
    let chunks = read_chunks(data)?;
    if chunks.first().map(|c| c.id.as_str()) != Some("ANIMHEAD") {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "missing ANIMHEAD header in .psa file".into(),
        });
    }
    let bone_count = find_chunk(&chunks, "BONENAMES").map_or(0, |c| c.elem_count);
    let mut sequences = Vec::new();
    if let Some(info) = find_chunk(&chunks, "ANIMINFO") {
        if info.elem_size >= 168 {
            for i in 0..info.elem_count {
                let rec = &info.data[i * info.elem_size..(i + 1) * info.elem_size];
                let mut r = BinaryReader::new(rec);
                let name = read_fixed_name(r.read_bytes(64)?);
                let _group = r.read_bytes(64)?;
                r.skip(24)?; // TotalBones, RootInclude, KeyComp, KeyQuotum, KeyReduction, TrackTime
                let rate = r.read_f32()?;
                r.skip(8)?; // StartBone, FirstRawFrame
                let num_frames = r.read_i32()?;
                sequences.push((name, num_frames, rate));
            }
        }
    }
    Ok(PsaSummary {
        bone_count,
        sequences,
    })
}

/// Read an ActorX `.psk` skeletal mesh into [`IrSkeletalMesh`].
pub fn read_psk(name: &str, data: &[u8]) -> Result<IrSkeletalMesh> {
    read_psk_mesh(name, data, false).map(|(mesh, _)| mesh)
}

/// Read an ActorX mesh and its material names in IR material table order.
/// Reject material and face data that the ActorX writer cannot preserve.
pub fn read_psk_with_material_names(
    name: &str,
    data: &[u8],
) -> Result<(IrSkeletalMesh, Vec<String>)> {
    read_psk_mesh(name, data, true)
}

fn read_psk_mesh(
    name: &str,
    data: &[u8],
    strict_materials: bool,
) -> Result<(IrSkeletalMesh, Vec<String>)> {
    let chunks = read_chunks(data)?;
    if chunks.first().map(|c| c.id.as_str()) != Some("ACTRHEAD") {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "missing ACTRHEAD header in .psk file".into(),
        });
    }

    let pnts = find_chunk(&chunks, "PNTS0000").ok_or_else(|| ParseError::InvalidData {
        offset: 0,
        message: "missing PNTS0000 chunk in .psk file".into(),
    })?;
    if pnts.elem_size < 12 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("PNTS0000 element size {} < 12", pnts.elem_size),
        });
    }
    let mut points = Vec::with_capacity(pnts.elem_count);
    for i in 0..pnts.elem_count {
        let mut r = BinaryReader::new(&pnts.data[i * pnts.elem_size..]);
        let x = r.read_f32()?;
        let y = r.read_f32()?;
        let z = r.read_f32()?;
        points.push([x, -y, z]);
    }

    let vtxw = find_chunk(&chunks, "VTXW0000").ok_or_else(|| ParseError::InvalidData {
        offset: 0,
        message: "missing VTXW0000 chunk in .psk file".into(),
    })?;
    if vtxw.elem_size < 16 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("VTXW0000 element size {} < 16", vtxw.elem_size),
        });
    }
    struct Wedge {
        point_idx: usize,
        uv: [f32; 2],
        mat_index: u8,
    }
    let mut wedges = Vec::with_capacity(vtxw.elem_count);
    let u16_point_index = points.len() <= 65_536;
    for i in 0..vtxw.elem_count {
        let mut r = BinaryReader::new(&vtxw.data[i * vtxw.elem_size..]);
        let point_idx = if u16_point_index {
            let p = r.read_u16()? as usize;
            r.skip(2)?; // original ActorX VVertex pads uint16 PointIndex with 2 uninitialized bytes
            p
        } else {
            r.read_u32()? as usize
        };
        if point_idx >= points.len() {
            return Err(ParseError::IndexOutOfRange {
                offset: 0,
                index: point_idx as i64,
                len: points.len(),
            });
        }
        let u = r.read_f32()?;
        let v = r.read_f32()?;
        let mat_index = r.read_u8()?;
        wedges.push(Wedge {
            point_idx,
            uv: [u, v],
            mat_index,
        });
    }

    let matt = find_chunk(&chunks, "MATT0000");
    if let Some(matt) = matt.filter(|m| strict_materials && m.elem_count > 0 && m.elem_size > 88) {
        return Err(ParseError::Unsupported(format!(
            "MATT0000 element size {} > 88 cannot be preserved",
            matt.elem_size
        )));
    }
    let mut matt_records = Vec::new();
    if let Some(matt) = matt.filter(|matt| matt.elem_size >= 88) {
        for (slot, rec) in matt.data.chunks_exact(matt.elem_size).enumerate() {
            let mut r = BinaryReader::new(rec);
            let name = r.read_bytes(64)?;
            if strict_materials && std::str::from_utf8(fixed_name_bytes(name)).is_err() {
                return Err(ParseError::Unsupported(format!(
                    "MATT0000 material slot {slot} has a non-UTF-8 name that cannot be preserved"
                )));
            }
            let texture_index = r.read_i32()?;
            let poly_flags = r.read_u32()?;
            if strict_materials && r.read_bytes(16)?.iter().any(|&byte| byte != 0) {
                return Err(ParseError::Unsupported(format!(
                    "MATT0000 material slot {slot} has nonzero auxiliary fields that cannot be preserved"
                )));
            }
            matt_records.push((name, texture_index, poly_flags));
        }
    }

    let (faces_chunk, wide_indices) = if let Some(c) = find_chunk(&chunks, "FACE3200") {
        (c, true)
    } else if let Some(c) = find_chunk(&chunks, "FACE0000") {
        (c, false)
    } else {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "missing FACE0000/FACE3200 chunk in .psk file".into(),
        });
    };
    let min_face_size = if wide_indices { 18 } else { 12 };
    if faces_chunk.elem_size < min_face_size {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!(
                "{} element size {} < {min_face_size}",
                faces_chunk.id, faces_chunk.elem_size
            ),
        });
    }

    let mut raw_faces: Vec<([u32; 3], u8, u32)> = Vec::with_capacity(faces_chunk.elem_count);
    let mut any_nonzero_face_mat = false;
    for i in 0..faces_chunk.elem_count {
        let mut r = BinaryReader::new(&faces_chunk.data[i * faces_chunk.elem_size..]);
        let w0 = if wide_indices {
            r.read_u32()?
        } else {
            r.read_u16()? as u32
        };
        let w1 = if wide_indices {
            r.read_u32()?
        } else {
            r.read_u16()? as u32
        };
        let w2 = if wide_indices {
            r.read_u32()?
        } else {
            r.read_u16()? as u32
        };
        for w in [w0, w1, w2] {
            if (w as usize) >= wedges.len() {
                return Err(ParseError::IndexOutOfRange {
                    offset: 0,
                    index: w as i64,
                    len: wedges.len(),
                });
            }
        }
        let mat_index = r.read_u8()?;
        let aux_mat_index = r.read_u8()?;
        if strict_materials && aux_mat_index != 0 {
            return Err(ParseError::Unsupported(format!(
                "{} face {i} has nonzero AuxMatIndex that cannot be preserved",
                faces_chunk.id
            )));
        }
        let smoothing_groups = r.read_u32()?;
        if mat_index != 0 {
            any_nonzero_face_mat = true;
        }
        // PSK swaps the first two wedge corners relative to CCW IR.
        raw_faces.push(([w1, w0, w2], mat_index, smoothing_groups));
    }

    // Legacy 2000-era ActorX PSKs (e.g. Epic's PS2 UT99 drop) write `0` on
    // every face and store the real material index on each wedge.
    let use_wedge_mats = !any_nonzero_face_mat && wedges.iter().any(|w| w.mat_index != 0);
    if let Some(matt) = matt.filter(|matt| {
        matt.elem_size < 88 && (!use_wedge_mats || (strict_materials && matt.elem_count != 0))
    }) {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("MATT0000 element size {} < 88", matt.elem_size),
        });
    }
    // A wedge indexes MATT with one byte, but MATT's TextureIndex is an i32.
    // Keep the original table and wedge indices if remapping would lose IDs or names.
    let mut remap_by_texture = use_wedge_mats
        && matt_records
            .iter()
            .all(|&(_, index, _)| u8::try_from(index).is_ok());
    let mut slot_flags = [None; 256];
    let mut legacy_names = HashMap::new();
    if remap_by_texture {
        for &(name, texture_index, flags) in &matt_records {
            let slot = texture_index as u8;
            slot_flags[slot as usize].get_or_insert(flags);
            let name = fixed_name_bytes(name);
            if *legacy_names.entry((slot, flags)).or_insert(name) != name {
                remap_by_texture = false;
                break;
            }
        }
    }
    let legacy_name = |slot, flags| {
        legacy_names
            .get(&(slot, flags))
            .map_or_else(String::new, |bytes| {
                String::from_utf8_lossy(bytes).into_owned()
            })
    };
    let remapped_face_material = |tri: &[u32; 3]| {
        tri.iter()
            .map(|&wi| {
                let wm = wedges[wi as usize].mat_index;
                matt_records.get(wm as usize).map_or_else(
                    || (wm, slot_flags[wm as usize].unwrap_or_default()),
                    |&(_, texture_index, flags)| (texture_index as u8, flags),
                )
            })
            .min_by_key(|&(slot, _)| slot)
            .unwrap_or_default()
    };
    let declared_slots = slot_flags
        .iter()
        .rposition(Option::is_some)
        .map_or(0, |slot| slot + 1);
    let mut variants: Vec<_> = legacy_names
        .keys()
        .copied()
        .filter(|&(slot, flags)| slot_flags[usize::from(slot)] != Some(flags))
        .collect();
    variants.sort_unstable();
    if remap_by_texture && !variants.is_empty() {
        // Both declared slots and face references without MATT records can grow the table.
        let used_slots = raw_faces
            .iter()
            .map(|(tri, _, _)| usize::from(remapped_face_material(tri).0) + 1)
            .max()
            .unwrap_or(0);
        remap_by_texture = declared_slots.max(used_slots) + variants.len() <= 256;
    }
    let mut tris_by_mat = HashMap::<_, Vec<_>>::new();
    let mut max_mat_index = 0usize;
    for (tri, face_mat, smoothing_groups) in raw_faces {
        let (mat_index, flags) = if remap_by_texture {
            remapped_face_material(&tri)
        } else if use_wedge_mats {
            let slot = tri
                .iter()
                .map(|&wi| wedges[wi as usize].mat_index)
                .min()
                .unwrap_or_default();
            (slot, 0)
        } else {
            (face_mat, 0)
        };
        max_mat_index = max_mat_index.max(mat_index as usize + 1);
        tris_by_mat
            .entry((mat_index, flags))
            .or_default()
            .push((tri, smoothing_groups));
    }

    let skeleton = match find_chunk(&chunks, "REFSKELT") {
        Some(c) => read_bones_chunk(c)?,
        None => IrSkeleton::new(),
    };
    let bone_count = skeleton.bones.len();

    let mut point_weights = vec![Vec::<IrInfluence>::new(); points.len()];
    if let Some(raw_weights) = find_chunk(&chunks, "RAWWEIGHTS") {
        if raw_weights.elem_size < 12 {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!("RAWWEIGHTS element size {} < 12", raw_weights.elem_size),
            });
        }
        for i in 0..raw_weights.elem_count {
            let mut r = BinaryReader::new(&raw_weights.data[i * raw_weights.elem_size..]);
            let weight = r.read_f32()?;
            let point_idx = r.read_i32()?;
            let bone_idx = r.read_i32()?;
            if !weight.is_finite() || weight <= 0.0 {
                continue;
            }
            let Ok(p) = usize::try_from(point_idx) else {
                continue;
            };
            let Ok(b) = u32::try_from(bone_idx) else {
                continue;
            };
            if p < points.len() && (b as usize) < bone_count {
                point_weights[p].push(IrInfluence { bone: b, weight });
            }
        }
        let mut by_bone = vec![0.0f64; bone_count];
        let mut merged = Vec::new();
        for infs in &mut point_weights {
            for inf in infs.iter() {
                by_bone[inf.bone as usize] += f64::from(inf.weight);
            }
            // Take each sum in first-seen order so tied weights keep their order.
            merged.clear();
            for inf in infs.iter() {
                let weight = std::mem::take(&mut by_bone[inf.bone as usize]);
                if weight > 0.0 {
                    merged.push((inf.bone, weight));
                }
            }
            merged.sort_by(|a, b| b.1.total_cmp(&a.1));
            merged.truncate(8);
            let total: f32 = merged.iter().map(|&(_, weight)| weight as f32).sum();
            let wide_total =
                (!total.is_finite()).then(|| merged.iter().map(|&(_, weight)| weight).sum::<f64>());
            infs.clear();
            infs.extend(merged.iter().map(|&(bone, weight)| IrInfluence {
                bone,
                weight: match wide_total {
                    Some(total) => (weight / total) as f32,
                    None => weight as f32 / total,
                },
            }));
        }
    }

    let mut mesh = IrSkeletalMesh::new(name);
    mesh.skeleton = skeleton;

    for w in &wedges {
        let mut v = IrVertex::new(points[w.point_idx], w.uv);
        v.influences = point_weights[w.point_idx].clone();
        mesh.add_vertex(v);
    }

    let base_slots = max_mat_index.max(declared_slots).max(1);
    let mut mat_keys: Vec<_> = tris_by_mat.keys().copied().collect();
    mat_keys.sort_unstable();
    for (slot, flags) in mat_keys {
        let mat_idx = if remap_by_texture {
            variants
                .binary_search(&(slot, flags))
                .map_or(usize::from(slot), |idx| base_slots + idx)
        } else {
            usize::from(slot)
        };
        let first_index = mesh.indices.len() as u32;
        let tris = &tris_by_mat[&(slot, flags)];
        for &(tri, smoothing_groups) in tris {
            mesh.indices.extend_from_slice(&tri);
            mesh.actorx_faces.push((tri, smoothing_groups));
        }
        mesh.sections.push(IrMeshSection {
            material_index: mat_idx as i32,
            first_index,
            index_count: (tris.len() * 3) as u32,
        });
    }

    mesh.actorx_vertex_layout = mesh
        .vertices
        .iter()
        .map(IrVertex::actorx_wedge_key)
        .collect();
    // PSK stores no normals.
    mesh.ensure_smooth_normals();

    let mut material_names = Vec::new();
    if remap_by_texture {
        // Keep the first material at its texture slot, then append flag variants.
        for (slot, flags) in slot_flags.iter().take(base_slots).enumerate() {
            let flags = flags.unwrap_or_default();
            mesh.materials.push(IrMeshMaterial {
                skin_index: slot as i32,
                poly_flags: flags,
                ..Default::default()
            });
            material_names.push(legacy_name(slot as u8, flags));
        }
        for (slot, flags) in variants {
            mesh.materials.push(IrMeshMaterial {
                skin_index: i32::from(slot),
                poly_flags: flags,
                ..Default::default()
            });
            material_names.push(legacy_name(slot, flags));
        }
    } else {
        for (name, texture_index, poly_flags) in matt_records {
            mesh.materials.push(IrMeshMaterial {
                skin_index: texture_index,
                poly_flags,
                ..Default::default()
            });
            material_names.push(String::from_utf8_lossy(fixed_name_bytes(name)).into_owned());
        }
        for i in mesh.materials.len()..max_mat_index.max(usize::from(matt.is_none())) {
            mesh.materials.push(IrMeshMaterial {
                skin_index: i as i32,
                ..Default::default()
            });
            material_names.push(String::new());
        }
    }
    Ok((mesh, material_names))
}

/// A loose `.psk` as a character: the mesh, its skeleton, and the animations
/// of each `.psa` in `psa_paths`, or of the `.psa` with the same name next to
/// it when none is given.
pub fn load_psk_character(
    path: &std::path::Path,
    name: Option<&str>,
    psa_paths: &[std::path::PathBuf],
) -> Result<crate::ir::IrCharacter> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("ActorXMesh");
    let mesh = read_psk(name.unwrap_or(stem), &std::fs::read(path)?)?;
    let mut character = crate::ir::IrCharacter::new(mesh.name.clone());
    character.skeleton = mesh.skeleton.clone();
    character.mesh = mesh;
    character.sync_mesh_skeleton();

    let mut psa_paths = psa_paths.to_vec();
    if psa_paths.is_empty() {
        let dir = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => std::path::Path::new("."),
        };
        let sibling = format!("{stem}.psa");
        if let Ok(entries) = std::fs::read_dir(dir) {
            psa_paths.extend(entries.flatten().map(|e| e.path()).filter(|p| {
                p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.eq_ignore_ascii_case(&sibling))
            }));
        }
    }
    for psa in &psa_paths {
        let (_, seqs) = read_psa(&std::fs::read(psa)?, Some(&character.skeleton))?;
        character.animations.extend(seqs);
    }
    Ok(character)
}

fn bind_pose_key(bone: &IrBone) -> ([u32; 3], [u32; 4]) {
    // The two signs of a quaternion describe the same orientation.
    let rotation = bone.bind_rotation;
    let negate = rotation
        .iter()
        .find(|&&value| value != 0.0)
        .is_some_and(|value| value.is_sign_negative());
    let bits = |value: f32| if value == 0.0 { 0 } else { value.to_bits() };
    (
        bone.bind_translation.map(bits),
        rotation.map(|value| bits(if negate { -value } else { value })),
    )
}

fn duplicate_poses_identify_slots(
    source: &IrSkeleton,
    target: &IrSkeleton,
    indices: &[usize],
) -> bool {
    let mut poses = HashSet::new();
    indices.iter().all(|&index| {
        let bone = &source.bones[index];
        let pose = bind_pose_key(bone);
        bone.bind_translation
            .iter()
            .chain(&bone.bind_rotation)
            .all(|value| value.is_finite())
            && pose == bind_pose_key(&target.bones[index])
            && poses.insert(pose)
    })
}

fn duplicate_siblings_reordered(
    source: &IrSkeleton,
    target: &IrSkeleton,
    indices: &[usize],
    source_children: &[Vec<usize>],
    target_children: &[Vec<usize>],
) -> bool {
    fn unique_positions<K: Eq + std::hash::Hash>(
        indices: &[usize],
        key: impl Fn(usize) -> K,
    ) -> HashMap<K, Option<usize>> {
        let mut positions = HashMap::new();
        for &index in indices {
            positions
                .entry(key(index))
                .and_modify(|unique| *unique = None)
                .or_insert(Some(index));
        }
        positions
    }

    fn reordered<K: Eq + std::hash::Hash>(
        indices: &[usize],
        source: impl Fn(usize) -> K,
        target: impl Fn(usize) -> K,
    ) -> bool {
        let target = unique_positions(indices, target);
        unique_positions(indices, source)
            .into_iter()
            .any(|(key, index)| {
                index.is_some()
                    && target
                        .get(&key)
                        .is_some_and(|at| at.is_some() && *at != index)
            })
    }

    let bind_key = |skeleton: &IrSkeleton, index: usize| {
        let bone = &skeleton.bones[index];
        (bone.parent, bind_pose_key(bone))
    };
    let child_key = |skeleton: &IrSkeleton, children: &[Vec<usize>], index: usize| {
        let mut names: Vec<_> = children[index]
            .iter()
            .map(|&child| skeleton.bones[child].name.clone())
            .collect();
        names.sort_unstable();
        (skeleton.bones[index].parent, names)
    };

    // A unique bind pose or child-name set found at another sibling's index
    // is evidence of a swap. Indistinguishable duplicates keep positional order.
    reordered(indices, |i| bind_key(source, i), |i| bind_key(target, i))
        || reordered(
            indices,
            |i| child_key(source, source_children, i),
            |i| child_key(target, target_children, i),
        )
}

/// Read an ActorX `.psa` animation archive, remapping tracks onto
/// `target_skeleton` by bone name if given. Ambiguous matches are errors.
pub fn read_psa(
    data: &[u8],
    target_skeleton: Option<&IrSkeleton>,
) -> Result<(IrSkeleton, Vec<IrAnimSequence>)> {
    let chunks = read_chunks(data)?;
    if chunks.first().map(|c| c.id.as_str()) != Some("ANIMHEAD") {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "missing ANIMHEAD header in .psa file".into(),
        });
    }
    let bones_chunk = find_chunk(&chunks, "BONENAMES").ok_or_else(|| ParseError::InvalidData {
        offset: 0,
        message: "missing BONENAMES chunk in .psa file".into(),
    })?;
    let psa_skel = read_bones_chunk(bones_chunk)?;

    let info_chunk = find_chunk(&chunks, "ANIMINFO").ok_or_else(|| ParseError::InvalidData {
        offset: 0,
        message: "missing ANIMINFO chunk in .psa file".into(),
    })?;
    if info_chunk.elem_size < 168 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("ANIMINFO element size {} < 168", info_chunk.elem_size),
        });
    }

    let keys_chunk = find_chunk(&chunks, "ANIMKEYS").ok_or_else(|| ParseError::InvalidData {
        offset: 0,
        message: "missing ANIMKEYS chunk in .psa file".into(),
    })?;
    if keys_chunk.elem_size < 32 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("ANIMKEYS element size {} < 32", keys_chunk.elem_size),
        });
    }

    let mut keys = Vec::with_capacity(keys_chunk.elem_count);
    for i in 0..keys_chunk.elem_count {
        let mut r = BinaryReader::new(&keys_chunk.data[i * keys_chunk.elem_size..]);
        let p = [r.read_f32()?, r.read_f32()?, r.read_f32()?];
        let q = [r.read_f32()?, r.read_f32()?, r.read_f32()?, r.read_f32()?];
        let _time = r.read_f32()?;
        keys.push(([p[0], -p[1], p[2]], [q[0], -q[1], q[2], -q[3]]));
    }

    let bone_map: Vec<Option<usize>> = match target_skeleton {
        Some(target) => {
            let mut by_name = HashMap::<_, (Vec<usize>, Vec<usize>)>::new();
            for (i, bone) in psa_skel.bones.iter().enumerate() {
                by_name.entry(bone.name.as_str()).or_default().0.push(i);
            }
            for (i, bone) in target.bones.iter().enumerate() {
                if let Some((_, indices)) = by_name.get_mut(bone.name.as_str()) {
                    indices.push(i);
                }
            }
            let mut bone_map = vec![None; psa_skel.bones.len()];
            let children = std::cell::OnceCell::new();
            // Some PSA writers fill every non-root parent field with zero.
            // Only consider this fallback for a completely matching name order.
            let flat_placeholder_order = bones_chunk
                .data
                .chunks_exact(bones_chunk.elem_size)
                .skip(1)
                .all(|record| record[72..76] == [0; 4])
                && psa_skel
                    .bones
                    .iter()
                    .map(|bone| &bone.name)
                    .eq(target.bones.iter().map(|bone| &bone.name));
            for bone in &psa_skel.bones {
                let Some((source, targets)) = by_name.remove(bone.name.as_str()) else {
                    continue;
                };
                if targets.is_empty() {
                    continue;
                }
                if source.len() == 1 && targets.len() == 1 {
                    bone_map[source[0]] = Some(targets[0]);
                    continue;
                }
                let parents_match = || {
                    source.iter().all(|&i| {
                        let parent = psa_skel.bones[i].parent;
                        parent == target.bones[i].parent
                            && (parent < 0
                                || psa_skel.bones.get(parent as usize).map(|b| &b.name)
                                    == target.bones.get(parent as usize).map(|b| &b.name))
                    })
                };
                let matches = source == targets
                    && if parents_match() {
                        let (source_children, target_children) = children
                            .get_or_init(|| (psa_skel.child_indices(), target.child_indices()));
                        !duplicate_siblings_reordered(
                            &psa_skel,
                            target,
                            &source,
                            source_children,
                            target_children,
                        )
                    } else {
                        flat_placeholder_order
                            && duplicate_poses_identify_slots(&psa_skel, target, &source)
                    };
                if !matches {
                    return Err(ParseError::InvalidData {
                        offset: 0,
                        message: format!("ambiguous PSA bone mapping for `{}`", bone.name),
                    });
                }
                for i in source {
                    bone_map[i] = Some(i);
                }
            }
            bone_map
        }
        None => (0..psa_skel.bones.len()).map(Some).collect(),
    };

    let mut sequences = Vec::with_capacity(info_chunk.elem_count);
    for i in 0..info_chunk.elem_count {
        let mut r = BinaryReader::new(&info_chunk.data[i * info_chunk.elem_size..]);
        let name = read_fixed_name(r.read_bytes(64)?);
        let _group = r.read_bytes(64)?;
        let total_bones = r.read_i32()?.max(0) as usize;
        let _root_include = r.read_i32()?;
        let _comp_style = r.read_i32()?;
        let _key_quotum = r.read_i32()?;
        let _key_reduction = r.read_f32()?;
        let _track_time = r.read_f32()?;
        let raw_rate = r.read_f32()?;
        let rate = if raw_rate.is_finite() && raw_rate > 0.001 {
            raw_rate
        } else {
            30.0
        };
        let _start_bone = r.read_i32()?;
        let first_raw_frame = r.read_i32()?.max(0) as usize;
        let num_raw_frames = r.read_i32()?.max(0) as usize;

        if total_bones == 0 || num_raw_frames == 0 {
            continue;
        }
        let stride = total_bones;
        let bone_limit = stride.min(bone_map.len());
        let max_frames = keys
            .len()
            .checked_div(stride)
            .unwrap_or(0)
            .saturating_sub(first_raw_frame);
        let frame_count = num_raw_frames.min(max_frames);
        let mut track_map: HashMap<usize, IrBoneTrack> = HashMap::new();
        for f in 0..frame_count {
            let Some(frame_idx) = first_raw_frame.checked_add(f) else {
                break;
            };
            let Some(frame_base) = frame_idx.checked_mul(stride) else {
                break;
            };
            if frame_base >= keys.len() {
                break;
            }
            let t_sec = f as f32 / rate;
            for (b, mapped_bone) in bone_map.iter().take(bone_limit).enumerate() {
                let Some(target_bone) = *mapped_bone else {
                    continue;
                };
                let Some(key_idx) = frame_base.checked_add(b) else {
                    break;
                };
                let Some(&(pos, rot)) = keys.get(key_idx) else {
                    break;
                };
                let tr = track_map
                    .entry(target_bone)
                    .or_insert_with(|| IrBoneTrack::new(target_bone));
                tr.times.push(t_sec);
                tr.translations.push(pos);
                // The source PSA bone determines the encoding before remapping.
                tr.rotations.push(if b > 0 {
                    [-rot[0], -rot[1], -rot[2], rot[3]]
                } else {
                    rot
                });
            }
        }
        let mut tracks: Vec<IrBoneTrack> = track_map.into_values().collect();
        tracks.sort_by_key(|t| t.bone);

        sequences.push(IrAnimSequence {
            name,
            rate,
            num_frames: frame_count as i32,
            tracks,
            curves: Vec::new(),
            notifies: Vec::new(),
        });
    }

    Ok((psa_skel, sequences))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::psa::export_psa;
    use crate::export::psk::export_psk;

    #[test]
    fn psk_and_psa_round_trip_standard_rotations() {
        let mut m = IrSkeletalMesh::new("Hero");
        m.skeleton.add_bone(IrBone::new("root", -1));
        let q_bind = [0.18257418f32, -0.36514837, 0.5477226, 0.7302967];
        let mut child = IrBone::new("pelvis", 0);
        child.bind_translation = [1.0, 2.0, 3.0];
        child.bind_rotation = q_bind;
        m.skeleton.add_bone(child);

        for (p, uv) in [
            ([0.0, 1.0, 0.0], [0.0, 0.0]),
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
        m.indices = vec![0, 1, 2];
        m.sections = vec![IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        }];
        m.materials = vec![IrMeshMaterial::default()];

        let psk = export_psk(&m, &["SkinMat".into()]).unwrap();
        let sum = inspect_psk(&psk).unwrap();
        assert_eq!(sum.point_count, 3);
        assert_eq!(sum.face_count, 1);
        assert_eq!(sum.bone_count, 2);
        assert_eq!(sum.materials, vec!["SkinMat"]);

        let imported = read_psk("Hero", &psk).unwrap();
        assert_eq!(imported.vertices.len(), 3);
        assert_eq!(imported.indices, vec![0, 1, 2]);
        assert_eq!(imported.skeleton.bones.len(), 2);
        assert_eq!(imported.skeleton.bones[0].parent, -1);
        assert_eq!(imported.skeleton.bones[1].parent, 0);
        assert_eq!(imported.skeleton.bones[1].bind_translation, [1.0, 2.0, 3.0]);
        for (a, b) in imported.skeleton.bones[1]
            .bind_rotation
            .iter()
            .zip(q_bind.iter())
        {
            assert!((a - b).abs() < 1e-5, "{a} != {b}");
        }
        assert_eq!(imported.vertices[0].position, [0.0, 1.0, 0.0]);
        assert_eq!(imported.vertices[0].influences.len(), 1);
        assert_eq!(imported.vertices[0].influences[0].bone, 1);

        // Trailing short padding bytes after valid chunks should not fail import.
        let mut padded_psk = psk.clone();
        padded_psk.extend_from_slice(&[0u8; 7]);
        assert_eq!(read_psk("Hero", &padded_psk).unwrap().vertices.len(), 3);

        // A material draws the mesh texture slot its `TextureIndex` names.
        let mut moved = psk.clone();
        let at = moved.windows(8).position(|w| w == b"MATT0000").unwrap() + 32 + 64;
        moved[at..at + 4].copy_from_slice(&3i32.to_le_bytes());
        let slots = read_psk("Hero", &moved).unwrap().materials;
        assert_eq!(slots[0].skin_index, 3);

        let mut tr = IrBoneTrack::new(1);
        tr.times = vec![0.0, 0.1];
        tr.translations = vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]];
        tr.rotations = vec![[0.0, 0.0, 0.0, 1.0], q_bind];
        let anim = IrAnimSequence {
            name: "Idle".into(),
            rate: 10.0,
            num_frames: 2,
            tracks: vec![tr],
            curves: Vec::new(),
            notifies: Vec::new(),
        };
        let psa = export_psa(&m.skeleton, &[anim]).unwrap();
        let psa_sum = inspect_psa(&psa).unwrap();
        assert_eq!(psa_sum.bone_count, 2);
        assert_eq!(psa_sum.sequences, vec![("Idle".into(), 2, 10.0)]);

        let (_, seqs) = read_psa(&psa, Some(&imported.skeleton)).unwrap();
        assert_eq!(seqs.len(), 1);
        assert_eq!(seqs[0].name, "Idle");
        let pelvis = seqs[0].tracks.iter().find(|t| t.bone == 1).unwrap();
        assert_eq!(pelvis.translations[1], [4.0, 5.0, 6.0]);
        for (a, b) in pelvis.rotations[1].iter().zip(q_bind.iter()) {
            assert!((a - b).abs() < 1e-5, "{a} != {b}");
        }
    }

    #[test]
    fn a_reloaded_psk_is_lit_from_outside() {
        // A tetrahedron around the origin, wound like every other reader's
        // meshes: outward is `(c - a) x (b - a)` in Unreal's axes.
        let mut m = IrSkeletalMesh::new("Tetra");
        m.skeleton.add_bone(IrBone::new("root", -1));
        for p in [
            [1.0, 1.0, 1.0],
            [1.0, -1.0, -1.0],
            [-1.0, 1.0, -1.0],
            [-1.0, -1.0, 1.0],
        ] {
            let mut v = IrVertex::new(p, [0.0, 0.0]);
            v.influences.push(IrInfluence {
                bone: 0,
                weight: 1.0,
            });
            m.add_vertex(v);
        }
        m.indices = vec![0, 2, 1, 0, 1, 3, 0, 3, 2, 1, 2, 3];
        m.sections = vec![IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 12,
        }];
        m.materials = vec![IrMeshMaterial::default()];
        m.ensure_smooth_normals();
        let outward = |mesh: &IrSkeletalMesh| {
            mesh.vertices.iter().all(|v| {
                v.position
                    .iter()
                    .zip(v.normal)
                    .map(|(p, n)| p * n)
                    .sum::<f32>()
                    > 1.5
            })
        };
        assert!(outward(&m), "{:?}", m.vertices);

        let back = read_psk("Tetra", &export_psk(&m, &["Skin".into()]).unwrap()).unwrap();
        assert_eq!(back.indices.len(), 12);
        assert!(outward(&back), "{:?}", back.vertices);
    }

    fn push_chunk(buf: &mut Vec<u8>, id: &str, elem_size: usize, data: &[u8]) {
        let mut hdr_id = [0u8; 20];
        let n = id.len().min(20);
        hdr_id[..n].copy_from_slice(&id.as_bytes()[..n]);
        buf.extend_from_slice(&hdr_id);
        buf.extend_from_slice(&1999801u32.to_le_bytes());
        buf.extend_from_slice(&(elem_size as u32).to_le_bytes());
        let count = data.len().checked_div(elem_size).unwrap_or(0);
        buf.extend_from_slice(&(count as u32).to_le_bytes());
        buf.extend_from_slice(data);
    }

    #[test]
    fn duplicate_psk_weights_merge_before_the_influence_cap() {
        let mut psk = Vec::new();
        push_chunk(&mut psk, "ACTRHEAD", 0, &[]);
        push_chunk(&mut psk, "PNTS0000", 12, &[0; 12]);
        push_chunk(&mut psk, "VTXW0000", 16, &[0; 16]);
        push_chunk(&mut psk, "FACE0000", 12, &[]);
        push_chunk(&mut psk, "REFSKELT", 120, &[0; 8 * 120]);
        let mut weights = Vec::new();
        for (bone, weight) in [5u32, 3, 1, 0, 2, 4, 6, 3]
            .into_iter()
            .map(|bone| (bone, 0.115f32))
            .chain([(7, 0.08)])
        {
            weights.extend_from_slice(&weight.to_le_bytes());
            weights.extend_from_slice(&0u32.to_le_bytes());
            weights.extend_from_slice(&bone.to_le_bytes());
        }
        push_chunk(&mut psk, "RAWWEIGHTS", 12, &weights);

        let mesh = read_psk("Weights", &psk).unwrap();
        let infs = &mesh.vertices[0].influences;
        let bones: Vec<_> = infs.iter().map(|inf| inf.bone).collect();
        assert_eq!(bones, [3, 5, 1, 0, 2, 4, 6, 7]);
        for (inf, expected) in infs
            .iter()
            .zip([0.23, 0.115, 0.115, 0.115, 0.115, 0.115, 0.115, 0.08])
        {
            assert!((inf.weight - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn legacy_wedges_preserve_flags_on_shared_texture_slots() {
        use crate::ir::material::PF_MASKED;
        let mut psk = Vec::new();
        push_chunk(&mut psk, "ACTRHEAD", 0, &[]);
        push_chunk(&mut psk, "PNTS0000", 12, &[0; 36]);
        let mut wedges = [0; 6 * 16];
        for i in 0..6 {
            wedges[i * 16] = (i % 3) as u8;
            wedges[i * 16 + 12] = (i / 3) as u8;
        }
        push_chunk(&mut psk, "VTXW0000", 16, &wedges);
        let mut faces = [0; 24];
        faces[..6].copy_from_slice(&[0, 0, 1, 0, 2, 0]);
        faces[12..18].copy_from_slice(&[3, 0, 4, 0, 5, 0]);
        push_chunk(&mut psk, "FACE0000", 12, &faces);
        push_chunk(&mut psk, "MATT0000", 88, &[0; 176]);
        let merged = read_psk("Same", &psk).unwrap();
        assert_eq!(merged.materials.len(), 1);
        assert_eq!(merged.sections[0].index_count, 6);
        let padding = psk.len() - 88 + 1;
        psk[padding] = b'X';
        let merged = read_psk("Padded", &psk).unwrap();
        assert_eq!(merged.materials.len(), 1);
        assert_eq!(merged.sections[0].index_count, 6);
        let flags = psk.len() - 88 + 68;
        psk[flags..flags + 4].copy_from_slice(&PF_MASKED.to_le_bytes());
        let mesh = read_psk("Mixed", &psk).unwrap();
        assert_eq!(mesh.sections.len(), 2);
        for (section, flags) in mesh.sections.iter().zip([0, PF_MASKED]) {
            let mat = &mesh.materials[section.material_index as usize];
            assert_eq!((mat.skin_index, mat.poly_flags), (0, flags));
            assert_eq!(section.index_count, 3);
        }
    }

    #[test]
    fn legacy_materials_that_would_lose_data_are_rejected_only_on_rewrite() {
        for (stride, name_bytes, expected_error) in [
            (88, [0xe9, 0xe8], Some("slot 0 has a non-UTF-8 name")),
            (72, *b"AB", Some("MATT0000 element size 72 < 88")),
            (88, [0, 0], None),
        ] {
            let mut psk = Vec::new();
            push_chunk(&mut psk, "ACTRHEAD", 0, &[]);
            push_chunk(&mut psk, "PNTS0000", 12, &[0; 36]);
            let mut wedges = [0; 48];
            for (i, wedge) in wedges.as_chunks_mut::<16>().0.iter_mut().enumerate() {
                wedge[0] = i as u8;
                wedge[12] = 1;
            }
            push_chunk(&mut psk, "VTXW0000", 16, &wedges);
            push_chunk(
                &mut psk,
                "FACE0000",
                12,
                &[0, 0, 1, 0, 2, 0, 0, 0, 0, 0, 0, 0],
            );
            let mut materials = vec![0; stride * 2];
            for (slot, byte) in name_bytes.into_iter().enumerate() {
                let record = &mut materials[slot * stride..][..stride];
                record[..4].copy_from_slice(&[b'C', b'a', b'f', byte]);
                record[4] = 0;
                record[5] = 0xe9; // Bytes after the first NUL are padding.
                record[64..68].copy_from_slice(&(slot as i32).to_le_bytes());
            }
            push_chunk(&mut psk, "MATT0000", stride, &materials);

            assert_eq!(read_psk("Legacy", &psk).unwrap().indices.len(), 3);
            let result = read_psk_with_material_names("Legacy", &psk);
            if let Some(expected_error) = expected_error {
                let err = result.unwrap_err();
                assert!(err.to_string().contains(expected_error), "{err}");
            } else {
                assert_eq!(result.unwrap().1, ["Caf", "Caf"]);
            }
        }
    }

    #[test]
    fn unsupported_face_and_material_fields_only_block_rewriting() {
        for (stride, material_aux, face_aux, expected) in [
            (92, 0, 0, "MATT0000 element size 92"),
            (88, 1, 0, "nonzero auxiliary fields"),
            (88, 0, 1, "nonzero AuxMatIndex"),
        ] {
            let mut psk = Vec::new();
            push_chunk(&mut psk, "ACTRHEAD", 0, &[]);
            push_chunk(&mut psk, "PNTS0000", 12, &[0; 36]);
            let mut wedges = [0; 48];
            for (i, wedge) in wedges.as_chunks_mut::<16>().0.iter_mut().enumerate() {
                wedge[0] = i as u8;
            }
            push_chunk(&mut psk, "VTXW0000", 16, &wedges);
            push_chunk(
                &mut psk,
                "FACE0000",
                12,
                &[0, 0, 1, 0, 2, 0, 0, face_aux, 0, 0, 0, 0],
            );
            let mut material = vec![0; stride];
            material[0] = b'A';
            material[72] = material_aux;
            push_chunk(&mut psk, "MATT0000", stride, &material);

            assert_eq!(read_psk("Editable", &psk).unwrap().indices.len(), 3);
            let error = read_psk_with_material_names("Editable", &psk).unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[test]
    fn legacy_materials_stay_distinct_when_texture_remapping_would_lose_data() {
        use crate::export::psk::export_psk_preserving_texture_indices;
        for indices in [[256_i32, 257], [-1, 0], [0, 0]] {
            let mut psk = Vec::new();
            push_chunk(&mut psk, "ACTRHEAD", 0, &[]);
            push_chunk(&mut psk, "PNTS0000", 12, &[0; 36]);
            let mut wedges = [0; 6 * 16];
            let mut faces = [0; 24];
            let mut materials = [0; 176];
            for (slot, index) in indices.iter().enumerate() {
                for point in 0..3 {
                    let w = slot * 3 + point;
                    wedges[w * 16] = point as u8;
                    wedges[w * 16 + 12] = slot as u8;
                    faces[slot * 12 + point * 2] = w as u8;
                }
                materials[slot * 88] = b'A' + slot as u8;
                materials[slot * 88 + 64..slot * 88 + 68].copy_from_slice(&index.to_le_bytes());
            }
            push_chunk(&mut psk, "VTXW0000", 16, &wedges);
            push_chunk(&mut psk, "FACE0000", 12, &faces);
            push_chunk(&mut psk, "MATT0000", 88, &materials);
            push_chunk(&mut psk, "REFSKELT", 120, &[0; 120]);
            let (mesh, names) = read_psk_with_material_names("Legacy", &psk).unwrap();
            assert_eq!(names, ["A", "B"]);
            assert_eq!(mesh.sections.len(), 2);
            let rewritten = export_psk_preserving_texture_indices(&mesh, &names).unwrap();
            let (back, names) = read_psk_with_material_names("Rewritten", &rewritten).unwrap();
            assert_eq!(names, ["A", "B"]);
            assert_eq!(back.sections.len(), 2);
            for (slot, index) in indices.iter().enumerate() {
                assert_eq!(back.sections[slot].material_index, slot as i32);
                assert_eq!(back.sections[slot].first_index, slot as u32 * 3);
                assert_eq!(back.sections[slot].index_count, 3);
                assert_eq!(back.materials[slot].skin_index, *index);
            }
        }
    }

    #[test]
    fn legacy_material_names_follow_texture_slots_and_flag_variants_on_rewrite() {
        use crate::export::psk::export_psk_preserving_texture_indices;
        use crate::ir::material::PF_MASKED;

        let materials = [("Hair", 1i32, 0), ("Body", 0, 0), ("Trim", 0, PF_MASKED)];
        for count in [2, 3] {
            let mut psk = Vec::new();
            push_chunk(&mut psk, "ACTRHEAD", 0, &[]);
            push_chunk(&mut psk, "PNTS0000", 12, &[0; 36]);
            let mut wedges = Vec::new();
            let mut faces = Vec::new();
            let mut records = Vec::new();
            for (slot, &(name, texture_index, flags)) in materials[..count].iter().enumerate() {
                let mut face = [0u8; 12];
                for point in 0..3 {
                    let mut wedge = [0u8; 16];
                    wedge[0] = point as u8;
                    wedge[12] = slot as u8;
                    wedges.extend(wedge);
                    face[point * 2] = (slot * 3 + point) as u8;
                }
                faces.extend(face);

                let mut material = [0; 88];
                material[..name.len()].copy_from_slice(name.as_bytes());
                material[64..68].copy_from_slice(&texture_index.to_le_bytes());
                material[68..72].copy_from_slice(&flags.to_le_bytes());
                records.extend(material);
            }
            push_chunk(&mut psk, "VTXW0000", 16, &wedges);
            push_chunk(&mut psk, "FACE0000", 12, &faces);
            push_chunk(&mut psk, "MATT0000", 88, &records);
            push_chunk(&mut psk, "REFSKELT", 120, &[0; 120]);

            let expected = &["Body", "Hair", "Trim"][..count];
            let (mesh, names) = read_psk_with_material_names("Legacy", &psk).unwrap();
            assert_eq!(names.as_slice(), expected);
            let rewritten = export_psk_preserving_texture_indices(&mesh, &names).unwrap();
            assert_eq!(
                inspect_psk(&rewritten).unwrap().materials.as_slice(),
                expected
            );
            let rewritten = read_psk("Rewritten", &rewritten).unwrap();
            assert_eq!(rewritten.materials, mesh.materials);
        }
    }

    #[test]
    fn legacy_texture_remapping_keeps_unused_materials_and_avoids_slot_overflow() {
        use crate::export::psk::export_psk_preserving_texture_indices;
        use crate::ir::material::PF_MASKED;

        for (records, expected_sections) in [
            (
                &[
                    ("Body", 0, 0),
                    ("Hair", 1, 0),
                    ("Unused", 2, 0),
                    ("Trim", 1, PF_MASKED),
                ][..],
                [0, 1],
            ),
            (&[("Body", 255, 0), ("Trim", 255, PF_MASKED)][..], [0, 1]),
            (&[("Body", 0, 0), ("Body ", 0, 0)][..], [0, 1]),
        ] {
            let mut psk = Vec::new();
            push_chunk(&mut psk, "ACTRHEAD", 0, &[]);
            push_chunk(&mut psk, "PNTS0000", 12, &[0; 36]);
            let mut wedges = [0; 6 * 16];
            let mut faces = [0; 24];
            for i in 0..6 {
                wedges[i * 16] = (i % 3) as u8;
                wedges[i * 16 + 12] = (i / 3) as u8;
                faces[i * 2 + (i / 3) * 6] = i as u8;
            }
            let mut materials = Vec::new();
            for &(name, texture, flags) in records {
                let mut material = [0; 88];
                material[..name.len()].copy_from_slice(name.as_bytes());
                material[64..68].copy_from_slice(&i32::to_le_bytes(texture));
                material[68..72].copy_from_slice(&flags.to_le_bytes());
                materials.extend(material);
            }
            push_chunk(&mut psk, "VTXW0000", 16, &wedges);
            push_chunk(&mut psk, "FACE0000", 12, &faces);
            push_chunk(&mut psk, "MATT0000", 88, &materials);
            push_chunk(&mut psk, "REFSKELT", 120, &[0; 120]);

            let (mesh, names) = read_psk_with_material_names("Legacy", &psk).unwrap();
            let rewritten = export_psk_preserving_texture_indices(&mesh, &names).unwrap();
            let (back, names) = read_psk_with_material_names("Rewritten", &rewritten).unwrap();
            let actual: Vec<_> = names
                .iter()
                .zip(&back.materials)
                .map(|(name, mat)| (name.as_str(), mat.skin_index, mat.poly_flags))
                .collect();
            assert_eq!(actual, records);
            assert_eq!(
                back.sections
                    .iter()
                    .map(|s| s.material_index)
                    .collect::<Vec<_>>(),
                expected_sections
            );
        }
    }

    fn two_frame_psa(names: &[&str], first: i32, frames: i32) -> Vec<u8> {
        let mut psa = Vec::new();
        push_chunk(&mut psa, "ANIMHEAD", 0, &[]);
        let mut bones = vec![0; 120 * names.len()];
        for (bone, name) in bones.as_chunks_mut::<120>().0.iter_mut().zip(names) {
            bone[..name.len()].copy_from_slice(name.as_bytes());
        }
        push_chunk(&mut psa, "BONENAMES", 120, &bones);
        let mut info = [0; 168];
        info[128..132].copy_from_slice(&(names.len() as i32).to_le_bytes());
        info[152..156].copy_from_slice(&10f32.to_le_bytes());
        info[160..164].copy_from_slice(&first.to_le_bytes());
        info[164..168].copy_from_slice(&frames.to_le_bytes());
        push_chunk(&mut psa, "ANIMINFO", 168, &info);
        let mut keys = vec![0; 2 * 32 * names.len()];
        for (i, key) in keys.as_chunks_mut::<32>().0.iter_mut().enumerate() {
            key[..4].copy_from_slice(&(i as f32).to_le_bytes());
        }
        push_chunk(&mut psa, "ANIMKEYS", 32, &keys);
        psa
    }

    #[test]
    fn duplicate_psa_bone_names_keep_separate_tracks() {
        let psa = two_frame_psa(&["Root", "Spine", "Spine", "Spare"], 0, 2);
        let (target, _) =
            read_psa(&two_frame_psa(&["Root", "Spine", "Spine"], 0, 2), None).unwrap();
        let (_, seqs) = read_psa(&psa, Some(&target)).unwrap();
        assert_eq!(seqs[0].tracks.len(), 3);
        for i in [1, 2] {
            let tr = &seqs[0].tracks[i];
            assert_eq!(tr.bone, i);
            assert_eq!(tr.times, [0.0, 0.1]);
            assert_eq!(tr.translations[1][0], (i + 4) as f32);
        }
    }

    #[test]
    fn shifted_duplicate_psa_bone_names_report_ambiguity() {
        let psa = two_frame_psa(&["Root", "Spine", "Spine"], 0, 2);
        for names in [
            &["Root", "Extra", "Spine", "Spine"][..],
            &["Root", "Extra", "Spine"],
        ] {
            let (target, _) = read_psa(&two_frame_psa(names, 0, 2), None).unwrap();
            let err = read_psa(&psa, Some(&target)).unwrap_err();
            assert!(err
                .to_string()
                .contains("ambiguous PSA bone mapping for `Spine`"));
        }
    }

    #[test]
    fn psa_does_not_accept_partial_duplicate_groups_or_different_parents() {
        let (mut target, _) = read_psa(
            &two_frame_psa(&["Root", "Spine", "Spine", "Hand"], 0, 2),
            None,
        )
        .unwrap();
        let psa = two_frame_psa(&["Root", "Spine", "Hand"], 0, 2);
        let err = read_psa(&psa, Some(&target)).unwrap_err();
        assert!(err
            .to_string()
            .contains("ambiguous PSA bone mapping for `Spine`"));

        target.bones[2].parent = 1;
        let psa = two_frame_psa(&["Root", "Spine", "Spine", "Hand"], 0, 2);
        let err = read_psa(&psa, Some(&target)).unwrap_err();
        assert!(err
            .to_string()
            .contains("ambiguous PSA bone mapping for `Spine`"));
    }

    #[test]
    fn psa_flat_placeholder_parents_require_independent_duplicate_identity() {
        let mut psa = two_frame_psa(&["Root", "Group", "Helper", "Helper"], 0, 2);
        let second_helper_x = 64 + 3 * 120 + 92;
        psa[second_helper_x..second_helper_x + 4].copy_from_slice(&1.0f32.to_le_bytes());
        let (mut target, _) = read_psa(&psa, None).unwrap();
        target.bones[2].parent = 1;
        target.bones[3].parent = 1;

        let (_, clips) = read_psa(&psa, Some(&target)).unwrap();
        let tracks: Vec<_> = clips[0]
            .tracks
            .iter()
            .map(|track| (track.bone, track.translations[0][0]))
            .collect();
        assert_eq!(tracks, [(0, 0.0), (1, 1.0), (2, 2.0), (3, 3.0)]);

        target.bones.swap(2, 3);
        assert!(read_psa(&psa, Some(&target)).is_err());
        target.bones.swap(2, 3);
        target.bones[3].bind_translation[0] = 0.0;
        psa[second_helper_x..second_helper_x + 4].fill(0);
        assert!(read_psa(&psa, Some(&target)).is_err());
    }

    #[test]
    fn psa_rejects_swapped_siblings_with_distinguishable_identity() {
        let mut psa = two_frame_psa(&["Root", "Helper", "Helper", "Child"], 0, 2);
        // BONENAMES starts after the two chunk headers. Give one sibling a
        // distinct bind translation and parent the child to that sibling.
        let bones = &mut psa[64..][..4 * 120];
        bones[120 + 92..120 + 96].copy_from_slice(&1.0f32.to_le_bytes());
        bones[360 + 72..360 + 76].copy_from_slice(&1i32.to_le_bytes());
        let (source, _) = read_psa(&psa, None).unwrap();
        assert!(read_psa(&psa, Some(&source)).is_ok());

        let mut target = source.clone();
        target.bones.swap(1, 2);
        let error = read_psa(&psa, Some(&target)).unwrap_err();
        assert!(error
            .to_string()
            .contains("ambiguous PSA bone mapping for `Helper`"));

        let mut target = source;
        target.bones[3].parent = 2;
        let error = read_psa(&psa, Some(&target)).unwrap_err();
        assert!(error
            .to_string()
            .contains("ambiguous PSA bone mapping for `Helper`"));
    }

    #[test]
    fn psa_remaps_unique_names_and_skips_missing_bones() {
        let psa = two_frame_psa(&["Root", "Hand", "Spine", "Spare"], 0, 2);
        let (target, _) = read_psa(&two_frame_psa(&["Root", "Spine", "Hand"], 0, 2), None).unwrap();
        let (_, seqs) = read_psa(&psa, Some(&target)).unwrap();
        let mapped: Vec<_> = seqs[0]
            .tracks
            .iter()
            .map(|tr| (tr.bone, tr.translations[0][0]))
            .collect();
        assert_eq!(mapped, [(0, 0.0), (1, 2.0), (2, 1.0)]);
    }

    #[test]
    fn truncated_psa_reports_only_complete_frames() {
        for (first, expected) in [(0, 2), (3, 0)] {
            let psa = two_frame_psa(&["Root"], first, 3);
            let (_, seqs) = read_psa(&psa, None).unwrap();
            assert_eq!(seqs[0].num_frames, expected);
            assert_eq!(
                seqs[0].tracks.first().map_or(0, |t| t.times.len()),
                expected as usize
            );
        }
    }

    #[test]
    fn malformed_psa_giant_frame_counts_and_cycles_do_not_hang() {
        let mut psa = Vec::new();
        push_chunk(&mut psa, "ANIMHEAD", 0, &[]);
        let mut bone = vec![0u8; 120];
        bone[..4].copy_from_slice(b"root");
        // Self-referential / forward parent index should clamp cleanly to 0 for non-root.
        bone[68..72].copy_from_slice(&99i32.to_le_bytes());
        let mut bones = bone.clone();
        bone[..4].copy_from_slice(b"chld");
        bones.extend_from_slice(&bone);
        push_chunk(&mut psa, "BONENAMES", 120, &bones);

        let mut info = vec![0u8; 168];
        info[..4].copy_from_slice(b"Doom");
        info[128..132].copy_from_slice(&i32::MAX.to_le_bytes()); // total_bones
        info[160..164].copy_from_slice(&i32::MAX.to_le_bytes()); // first_raw_frame
        info[164..168].copy_from_slice(&i32::MAX.to_le_bytes()); // num_raw_frames
        push_chunk(&mut psa, "ANIMINFO", 168, &info);
        push_chunk(&mut psa, "ANIMKEYS", 32, &[0u8; 32]);

        let (skel, seqs) = read_psa(&psa, None).unwrap();
        assert_eq!(skel.bones[0].parent, -1);
        assert_eq!(skel.bones[1].parent, 0);
        assert_eq!(seqs.len(), 1);
        assert!(seqs[0].tracks.is_empty());
    }
}
