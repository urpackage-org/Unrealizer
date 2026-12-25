// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UTX build 763 (Nov 2001, the shared UT2003 / Unreal Championship
//! prototype, package version 94) player bodies: `ecaSkin` + `ecaMesh` +
//! `ecaAnim`, the native `Deca*` classes that came before `USkeletalMesh`.
//!
//! Layout from `Engine.dll` (`DecaSkin::Serialize`, `DecaMesh::Serialize`,
//! `DecaAnim::Serialize`, `ImportDecaModel`); see `docs/findings.md`. Bones
//! are packed `int16`: quaternion / 16383, position / 100. The importer
//! already mirrored the PSK into engine space. Undo the stored child
//! conjugation for Standard IR in both bind poses and animation keys.

use crate::assets::common::{
    ensure_count, export_class_name, export_reader, import_path, read_fbox, read_fname_text,
    read_fsphere, read_object_ref, skip_fixed, skip_property_list, PkgReader,
};
use crate::error::{ParseError, Result};
use crate::ir::mesh::LegacyMeshPlacement;
use crate::ir::{
    IrAnimSequence, IrBone, IrBoneTrack, IrCharacter, IrInfluence, IrMeshMaterial, IrMeshSection,
    IrSkeletalMesh, IrSkeleton, IrVertex,
};
use crate::package::{ExportEntry, ObjectRef, Package};

/// Export class of a mesh (skin LODs + placement + default animation).
pub const MESH_CLASS: &str = "ecaMesh";
const SKIN_CLASS: &str = "ecaSkin";
const ANIM_CLASS: &str = "ecaAnim";

const QUAT_SCALE: f32 = 16383.0;
const POS_SCALE: f32 = 100.0;

/// `true` when `export` is an `ecaMesh`.
pub fn is_mesh(pkg: &Package, export: &ExportEntry) -> bool {
    export_class_name(pkg, export).eq_ignore_ascii_case(MESH_CLASS)
}

/// Section index list kinds (`DecaSkin` section field 5).
const LIST: i32 = 2;

/// Packed bone (`DecaSkin` / `DecaAnim` reference skeleton, 26 bytes + name).
struct RawBone {
    name: String,
    flags: i32,
    rotation: [f32; 4],
    position: [f32; 3],
    parent: i16,
    /// Byte offset of this bone's key inside an `ecaAnim` key record.
    key_offset: u16,
}

fn read_bone(r: &mut PkgReader<'_>, pkg: &Package) -> Result<RawBone> {
    let name = read_fname_text(r, pkg)?;
    let flags = r.read_i32()?;
    let mut rotation = [0.0; 4];
    for c in &mut rotation {
        *c = f32::from(r.read_i16()?) / QUAT_SCALE;
    }
    let mut position = [0.0; 3];
    for c in &mut position {
        *c = f32::from(r.read_i16()?) / POS_SCALE;
    }
    let _unknown = r.read_i32()?;
    let parent = r.read_i16()?;
    let key_offset = r.read_u16()?;
    Ok(RawBone {
        name,
        flags,
        rotation: normalize(rotation),
        position,
        parent,
        key_offset,
    })
}

fn read_bones(r: &mut PkgReader<'_>, pkg: &Package) -> Result<Vec<RawBone>> {
    let count = ensure_count(r.read_array_count()?, "eca bones")?;
    (0..count).map(|_| read_bone(r, pkg)).collect()
}

fn normalize(q: [f32; 4]) -> [f32; 4] {
    let len = q.iter().map(|c| c * c).sum::<f32>().sqrt();
    if len > 1e-6 {
        q.map(|c| c / len)
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

fn read_u16_array(r: &mut PkgReader<'_>) -> Result<Vec<u16>> {
    let count = ensure_count(r.read_array_count()?, "eca indices")?;
    (0..count).map(|_| r.read_u16()).collect()
}

/// `DecaSkin`: one LOD of geometry with its skeleton.
struct Skin {
    bones: Vec<RawBone>,
    /// (material slot, kind, wedge indices).
    sections: Vec<(u16, i32, Vec<u16>)>,
    /// (position, normal).
    points: Vec<([f32; 3], [f32; 3])>,
    /// (point, bone, weight).
    influences: Vec<(u16, u16, f32)>,
    /// (u, v, point).
    wedges: Vec<(f32, f32, u16)>,
}

fn read_skin(r: &mut PkgReader<'_>, pkg: &Package) -> Result<Skin> {
    skip_property_list(r, pkg)?;
    let _num_points = r.read_i32()?;
    let _num_wedges = r.read_i32()?;
    let bones = read_bones(r, pkg)?;
    let count = ensure_count(r.read_array_count()?, "eca sections")?;
    let mut sections = Vec::with_capacity(count.min(256));
    for _ in 0..count {
        let _a = r.read_u16()?;
        let _b = r.read_i32()?;
        let material = r.read_u16()?;
        let indices = read_u16_array(r)?;
        let _primitive_count = r.read_i32()?;
        let kind = r.read_i32()?;
        let _c = r.read_i32()?;
        sections.push((material, kind, indices));
    }
    let inverse_binds = r.read_array_count()?; // 3x4 float matrices
    skip_fixed(r, inverse_binds, 48)?;
    let count = ensure_count(r.read_array_count()?, "eca points")?;
    let mut points = Vec::with_capacity(count.min(r.remaining() / 24));
    for _ in 0..count {
        let p = r.read_fvector()?;
        let n = r.read_fvector()?;
        points.push(([p.x, p.y, p.z], [n.x, n.y, n.z]));
    }
    let count = ensure_count(r.read_array_count()?, "eca influences")?;
    let mut influences = Vec::with_capacity(count.min(r.remaining() / 8));
    for _ in 0..count {
        influences.push((r.read_u16()?, r.read_u16()?, r.read_f32()?));
    }
    let _unknown = r.read_i32()?;
    let count = ensure_count(r.read_array_count()?, "eca wedges")?;
    let mut wedges = Vec::with_capacity(count.min(r.remaining() / 10));
    for _ in 0..count {
        wedges.push((r.read_f32()?, r.read_f32()?, r.read_u16()?));
    }
    // Point faces (3 points, 3 edges, flag) and edges: shadow data, unused.
    let faces = r.read_array_count()?;
    skip_fixed(r, faces, 14)?;
    let edges = r.read_array_count()?;
    skip_fixed(r, edges, 26)?;
    Ok(Skin {
        bones,
        sections,
        points,
        influences,
        wedges,
    })
}

/// True when bone `index` names itself or a later bone as its parent. The
/// skeletons are stored parent first, so such a link is damage: some skins
/// hold `index + 1` for a few bones (a loop with the real child).
fn has_forward_parent(index: usize, bone: &RawBone) -> bool {
    index > 0 && usize::try_from(bone.parent).is_ok_and(|p| p >= index)
}

/// Replace forward parent links in `bones` with the links of `other`, a
/// skeleton with the same bones in the same order. Returns true when none
/// is left.
fn adopt_parents(bones: &mut [RawBone], other: &[RawBone]) -> bool {
    let same =
        other.len() == bones.len() && other.iter().zip(&*bones).all(|(a, b)| a.name == b.name);
    let mut clean = true;
    for (i, bone) in bones.iter_mut().enumerate() {
        if !has_forward_parent(i, bone) {
            continue;
        }
        if same && !has_forward_parent(i, &other[i]) {
            bone.parent = other[i].parent;
        } else {
            clean = false;
        }
    }
    clean
}

/// Mend damaged parent links from the other skins of the package: its lower
/// LODs and sibling bodies share the skeleton and hold the right links.
fn repair_parents(bones: &mut [RawBone], pkg: &Package, data: &[u8]) {
    if !bones
        .iter()
        .enumerate()
        .any(|(i, b)| has_forward_parent(i, b))
    {
        return;
    }
    for export in &pkg.exports {
        if !export_class_name(pkg, export).eq_ignore_ascii_case(SKIN_CLASS) {
            continue;
        }
        let other = export_reader(pkg, export, data).and_then(|mut r| {
            skip_property_list(&mut r, pkg)?;
            r.read_i32()?;
            r.read_i32()?;
            read_bones(&mut r, pkg)
        });
        if other.is_ok_and(|other| adopt_parents(bones, &other)) {
            return;
        }
    }
}

fn validate_parents(bones: &[RawBone]) -> Result<()> {
    // Bone zero is always the root. Stop at chains checked by earlier walks.
    let mut seen = vec![0; bones.len()];
    for start in 1..bones.len() {
        let mut i = start;
        while i != 0 {
            if seen[i] == start {
                return Err(ParseError::InvalidData {
                    offset: 0,
                    message: format!("ecaSkin parent cycle at {}", bones[i].name),
                });
            }
            if seen[i] != 0 || bones[i].parent == -1 {
                break;
            }
            seen[i] = start;
            let parent = bones[i].parent;
            if parent < 0 || parent as usize >= bones.len() {
                return Err(ParseError::IndexOutOfRange {
                    offset: 0,
                    index: i64::from(parent),
                    len: bones.len(),
                });
            }
            i = parent as usize;
        }
    }
    Ok(())
}

/// Triangles of one section: a list, or a strip whose odd triangles swap
/// their first two corners (degenerate joins dropped). Stored order already
/// winds front faces the way IR expects.
fn section_triangles(kind: i32, indices: &[u16]) -> Vec<[u32; 3]> {
    if kind == LIST {
        return indices
            .as_chunks::<3>()
            .0
            .iter()
            .map(|t| t.map(u32::from))
            .collect();
    }
    let mut out = Vec::new();
    for (i, w) in indices.windows(3).enumerate() {
        let (a, b, c) = (w[0], w[1], w[2]);
        if a == b || b == c || a == c {
            continue;
        }
        let t = if i % 2 == 0 { [a, b, c] } else { [b, a, c] };
        out.push(t.map(u32::from));
    }
    out
}

fn standard_rotation(q: [f32; 4], is_child: bool) -> [f32; 4] {
    if is_child {
        [-q[0], -q[1], -q[2], q[3]]
    } else {
        q
    }
}

fn build_skeleton(bones: &[RawBone]) -> IrSkeleton {
    let mut skeleton = IrSkeleton::new();
    for (i, b) in bones.iter().enumerate() {
        let parent = if i == 0 { -1 } else { i32::from(b.parent) };
        let mut bone = IrBone::new(b.name.clone(), parent);
        bone.bind_rotation = standard_rotation(b.rotation, i > 0);
        bone.bind_translation = b.position;
        skeleton.add_bone(bone);
    }
    skeleton
}

fn build_mesh(name: &str, skin: &Skin) -> IrSkeletalMesh {
    let mut per_point: Vec<Vec<IrInfluence>> = vec![Vec::new(); skin.points.len()];
    for &(point, bone, weight) in &skin.influences {
        if let Some(list) = per_point.get_mut(usize::from(point)) {
            list.push(IrInfluence {
                bone: u32::from(bone),
                weight,
            });
        }
    }
    for list in &mut per_point {
        list.sort_by(|a, b| b.weight.total_cmp(&a.weight));
        list.truncate(8);
    }

    let mut mesh = IrSkeletalMesh::new(name);
    mesh.meters_per_uu = crate::ir::METERS_PER_UU_UE1_UE2;
    mesh.skeleton = build_skeleton(&skin.bones);
    for &(u, v, point) in &skin.wedges {
        let (position, normal) = skin
            .points
            .get(usize::from(point))
            .copied()
            .unwrap_or(([0.0; 3], [0.0, 0.0, 1.0]));
        let mut vertex = IrVertex::new(position, [u, v]);
        vertex.normal = normal;
        vertex.influences = per_point
            .get(usize::from(point))
            .cloned()
            .unwrap_or_default();
        mesh.add_vertex(vertex);
    }
    let wedge_count = skin.wedges.len() as u32;
    let mut slots = 0;
    for (material, kind, indices) in &skin.sections {
        let first = mesh.indices.len() as u32;
        for t in section_triangles(*kind, indices) {
            if t.iter().all(|&i| i < wedge_count) {
                mesh.indices.extend(t);
            }
        }
        mesh.sections.push(IrMeshSection {
            material_index: i32::from(*material),
            first_index: first,
            index_count: mesh.indices.len() as u32 - first,
        });
        slots = slots.max(usize::from(*material) + 1);
    }
    mesh.materials = (0..slots as i32)
        .map(|i| IrMeshMaterial {
            poly_flags: 0,
            texture_ref: 0,
            skin_index: i,
        })
        .collect();
    mesh
}

/// `DecaMesh`: skin LODs (best first), default animation, placement.
struct MeshInfo {
    skins: Vec<i32>,
    animation: i32,
    placement: LegacyMeshPlacement,
}

fn read_mesh_info(r: &mut PkgReader<'_>, pkg: &Package) -> Result<MeshInfo> {
    skip_property_list(r, pkg)?;
    let _bounding_box = read_fbox(r)?;
    let _bounding_sphere = read_fsphere(r)?;
    let count = ensure_count(r.read_array_count()?, "eca skins")?;
    let skins = (0..count)
        .map(|_| read_object_ref(r))
        .collect::<Result<Vec<_>>>()?;
    let animation = read_object_ref(r)?;
    let _current_animation = read_object_ref(r)?;
    let origin = r.read_fvector()?;
    let scale = r.read_fvector()?;
    let rotation = [r.read_i32()?, r.read_i32()?, r.read_i32()?];
    // Then: extra objects, weapon attachments (bone, tag, matrix), last skin.
    Ok(MeshInfo {
        skins,
        animation,
        placement: LegacyMeshPlacement {
            origin: [origin.x, origin.y, origin.z],
            rotation,
            scale: [scale.x, scale.y, scale.z],
        },
    })
}

fn find_class_export<'a>(
    pkg: &'a Package,
    class: &str,
    name: Option<&str>,
) -> Result<&'a ExportEntry> {
    pkg.exports
        .iter()
        .find(|e| {
            export_class_name(pkg, e).eq_ignore_ascii_case(class)
                && name.is_none_or(|n| e.object_name.eq_ignore_ascii_case(n))
        })
        .ok_or_else(|| ParseError::MissingExport {
            name: name.unwrap_or(class).to_string(),
        })
}

/// Read a named `ecaMesh` (first one when `mesh_name` is `None`): its best
/// skin LOD as the mesh, its placement, and its default `ecaAnim` (read when
/// it is in this package; otherwise named in `external_animation`).
pub fn read_character_named(
    pkg: &Package,
    data: &[u8],
    mesh_name: Option<&str>,
) -> Result<IrCharacter> {
    let export = find_class_export(pkg, MESH_CLASS, mesh_name)?;
    let info = read_mesh_info(&mut export_reader(pkg, export, data)?, pkg)?;
    let skin_export = info
        .skins
        .first()
        .and_then(|&r| match ObjectRef::from_raw(r) {
            ObjectRef::Export(i) => pkg.exports.get(i as usize),
            _ => None,
        })
        .filter(|e| export_class_name(pkg, e).eq_ignore_ascii_case(SKIN_CLASS))
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: format!("{} names no ecaSkin in this package", export.object_name),
        })?;
    let mut skin = read_skin(&mut export_reader(pkg, skin_export, data)?, pkg)?;
    repair_parents(&mut skin.bones, pkg, data);
    validate_parents(&skin.bones)?;
    let mut mesh = build_mesh(&export.object_name, &skin);
    mesh.legacy_placement = Some(info.placement);

    let mut character = IrCharacter::new(mesh.name.clone());
    character.skeleton = mesh.skeleton.clone();
    character.mesh = mesh;
    character.sync_mesh_skeleton();
    match ObjectRef::from_raw(info.animation) {
        ObjectRef::Export(i) => {
            if let Some(anim) = pkg.exports.get(i as usize) {
                character.animations = read_animations(pkg, anim, data, &character.skeleton)?;
            }
        }
        ObjectRef::Import(i) => character.external_animation = import_path(pkg, i),
        ObjectRef::Null => {}
    }
    Ok(character)
}

/// Read the `ecaAnim` called `name` and map its tracks onto `skeleton` by
/// bone name (meshes link animation sets in another package).
pub fn read_animation_set(
    pkg: &Package,
    data: &[u8],
    name: &str,
    skeleton: &IrSkeleton,
) -> Result<Vec<IrAnimSequence>> {
    let export = find_class_export(pkg, ANIM_CLASS, Some(name))?;
    read_animations(pkg, export, data, skeleton)
}

/// Bone key flags: bit 0 = no position stored, bit 1 = no rotation stored.
const NO_POSITION: i32 = 1;
const NO_ROTATION: i32 = 2;

fn read_animations(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    skeleton: &IrSkeleton,
) -> Result<Vec<IrAnimSequence>> {
    let mut r = export_reader(pkg, export, data)?;
    skip_property_list(&mut r, pkg)?;
    let bones = read_bones(&mut r, pkg)?;
    struct Seq {
        first: usize,
        keys: usize,
        rate: f32,
        times: Vec<f32>,
        name: String,
        frames: f32,
    }
    let count = ensure_count(r.read_array_count()?, "eca sequences")?;
    let mut seqs = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        let first = usize::from(r.read_u16()?);
        let keys = usize::from(r.read_u16()?);
        let rate = r.read_f32()?;
        let n = ensure_count(r.read_array_count()?, "eca key times")?;
        let times = (0..n).map(|_| r.read_f32()).collect::<Result<Vec<_>>>()?;
        let name = read_fname_text(&mut r, pkg)?;
        let _group = read_fname_text(&mut r, pkg)?;
        let frames = r.read_f32()?;
        seqs.push(Seq {
            first,
            keys,
            rate,
            times,
            name,
            frames,
        });
    }
    let n = ensure_count(r.read_array_count()?, "eca key data")?;
    let blob = r.read_bytes(n)?;
    let key_size = usize::try_from(r.read_i32()?).unwrap_or(0);
    // A set without key data has nothing to read past.
    for bone in bones.iter().filter(|_| !blob.is_empty()) {
        let width = 8 * usize::from(bone.flags & NO_ROTATION == 0)
            + 6 * usize::from(bone.flags & NO_POSITION == 0);
        if width != 0 && usize::from(bone.key_offset) + width > key_size {
            return Err(ParseError::InvalidData {
                offset: r.pos() - 4,
                message: format!(
                    "ecaAnim key for {} exceeds the {key_size}-byte record",
                    bone.name
                ),
            });
        }
    }

    let i16_at = |o: usize| -> Option<f32> {
        blob.get(o..o + 2)
            .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])))
    };
    let mut out = Vec::with_capacity(seqs.len());
    for seq in &seqs {
        let mut anim = IrAnimSequence::new(seq.name.clone());
        anim.rate = seq.rate;
        anim.num_frames = seq.frames.round() as i32;
        let seconds = seq.frames / seq.rate.max(0.001);
        for bone in &bones {
            if bone.flags & (NO_POSITION | NO_ROTATION) == NO_POSITION | NO_ROTATION {
                continue;
            }
            let Some(index) = super::animation_bone(skeleton, &bone.name) else {
                continue;
            };
            let mut track = IrBoneTrack::new(index);
            for k in 0..seq.keys {
                let mut o = (seq.first + k) * key_size + usize::from(bone.key_offset);
                let mut rotation = None;
                if bone.flags & NO_ROTATION == 0 {
                    let q: Option<Vec<f32>> = (0..4).map(|c| i16_at(o + 2 * c)).collect();
                    let Some(q) = q else { break };
                    let q = normalize([q[0], q[1], q[2], q[3]].map(|c| c / QUAT_SCALE));
                    rotation = Some(standard_rotation(q, index > 0));
                    o += 8;
                }
                let mut position = None;
                if bone.flags & NO_POSITION == 0 {
                    let p: Option<Vec<f32>> = (0..3).map(|c| i16_at(o + 2 * c)).collect();
                    let Some(p) = p else { break };
                    position = Some([p[0], p[1], p[2]].map(|c| c / POS_SCALE));
                }
                // Key times are fractions of the sequence.
                let t = seq
                    .times
                    .get(k)
                    .copied()
                    .unwrap_or(k as f32 / seq.keys as f32);
                track.times.push(t * seconds);
                track.rotations.extend(rotation);
                track.translations.extend(position);
            }
            if !track.times.is_empty() {
                anim.tracks.push(track);
            }
        }
        out.push(anim);
    }
    Ok(out)
}

/// The `PlayerSkins` textures the build's player classes give an
/// `m<Name>` / `mMenu<Name>` mesh: slot 0 `<Name>BodyA`, slot 1
/// `<Name>HeadA` (the `<Name>A` class; `<Name>B` swaps in `HeadB`).
pub fn default_skin_name(mesh_name: &str, slot: i32) -> Option<String> {
    let base = mesh_name.strip_prefix('m')?;
    let base = base.strip_prefix("Menu").unwrap_or(base);
    let part = match slot {
        0 => "BodyA",
        1 => "HeadA",
        _ => return None,
    };
    (!base.is_empty()).then(|| format!("{base}{part}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_drop_degenerate_joins_and_alternate_winding() {
        // 0 1 2 3 | 3 (degenerate join) | 4 5 6
        let tris = section_triangles(3, &[0, 1, 2, 3, 3, 4, 5, 6]);
        assert_eq!(tris, vec![[0, 1, 2], [2, 1, 3], [3, 4, 5], [5, 4, 6]]);
        assert_eq!(section_triangles(LIST, &[0, 1, 2, 3]), vec![[0, 1, 2]]);
    }

    #[test]
    fn rejects_cycles_unless_a_donor_repairs_them() {
        let mut pkg = Package::parse(&crate::package::build_minimal_ue1_package()).unwrap();
        pkg.names[0].name = "None".into();
        pkg.imports[0].object_name = MESH_CLASS.into();
        pkg.imports.push(pkg.imports[0].clone());
        pkg.imports[1].object_name = SKIN_CLASS.into();
        let mut data = vec![0; 1 + 41]; // properties, bounds
        data.extend([1, 2, 0, 0]); // first skin, no animation
        data.extend([0; 36]);
        pkg.exports[0].serial_offset = 0;
        pkg.exports[0].serial_size = data.len() as i64;
        for hip_parent in [2, 0] {
            let start = data.len();
            data.extend([0; 9]); // properties, point and wedge counts
            data.push(3);
            for parent in [0, hip_parent, 1] {
                data.extend([1]); // name
                data.extend([0; 22]);
                data.extend([parent, 0, 0, 0]);
            }
            data.extend([0; 12]); // empty arrays and unknown i32
            pkg.exports.push(ExportEntry {
                class: ObjectRef::Import(1),
                serial_offset: start as i64,
                serial_size: (data.len() - start) as i64,
                ..pkg.exports[0].clone()
            });
            let result = read_character_named(&pkg, &data, None);
            if hip_parent == 2 {
                assert!(result.unwrap_err().to_string().contains("cycle"));
            } else {
                assert_eq!(result.unwrap().skeleton.bones[1].parent, 0);
            }
        }
    }

    fn rotation_keys(offset: u16, skeleton: &IrSkeleton) -> Result<Vec<IrAnimSequence>> {
        let mut pkg = Package::parse(&crate::package::build_minimal_ue1_package())?;
        pkg.names[0].name = "None".into();
        pkg.names[1].name = "HEAD".into();
        let mut data = vec![0, 1, 1]; // properties, one bone, name
        data.extend(NO_POSITION.to_le_bytes());
        data.extend([0; 20]);
        data.extend(offset.to_le_bytes());
        data.extend([1, 0, 0, 2, 0]); // one sequence, two keys
        data.extend(10f32.to_le_bytes());
        data.extend([0, 1, 0]); // no times, name, group
        data.extend(2f32.to_le_bytes());
        data.push(16);
        for c in [0i16, 0, 0, 16383, 16383, 0, 0, 0] {
            data.extend(c.to_le_bytes());
        }
        data.extend(8i32.to_le_bytes());
        pkg.exports[0].serial_offset = 0;
        pkg.exports[0].serial_size = data.len() as i64;
        read_animations(&pkg, &pkg.exports[0], &data, skeleton)
    }

    #[test]
    fn bone_keys_must_fit_one_record() {
        let mut skeleton = IrSkeleton::new();
        skeleton.add_bone(IrBone::new("HEAD", -1));
        let seqs = rotation_keys(0, &skeleton).unwrap();
        assert_eq!(seqs[0].tracks[0].rotations.len(), 2);
        assert!(rotation_keys(4, &skeleton).is_err());
    }

    #[test]
    fn external_tracks_prefer_exact_then_unique_case_matches() {
        let mut skeleton = IrSkeleton::new();
        skeleton.add_bone(IrBone::new("Head", -1));
        let seqs = rotation_keys(0, &skeleton).unwrap();
        assert_eq!(seqs[0].tracks[0].rotations.len(), 2);
        skeleton.add_bone(IrBone::new("head", 0));
        assert!(rotation_keys(0, &skeleton).unwrap()[0].tracks.is_empty());
        skeleton.add_bone(IrBone::new("HEAD", 0));
        assert_eq!(rotation_keys(0, &skeleton).unwrap()[0].tracks[0].bone, 2);
    }

    #[test]
    fn forward_parent_links_are_mended_from_a_twin_skeleton() {
        let bone = |name: &str, parent: i16| RawBone {
            name: name.into(),
            flags: 0,
            rotation: [0.0, 0.0, 0.0, 1.0],
            position: [0.0; 3],
            parent,
            key_offset: 0,
        };
        let parents = |b: &[RawBone]| b.iter().map(|b| b.parent).collect::<Vec<_>>();
        let good = [
            bone("Root", 0),
            bone("Hip", 0),
            bone("Spine", 1),
            bone("Leg", 1),
        ];
        // Hip names Spine (index + 1) as its parent: a loop.
        let mut bones = [
            bone("Root", 0),
            bone("Hip", 2),
            bone("Spine", 1),
            bone("Leg", 1),
        ];
        // A different skeleton is no source, nor is one with the same damage.
        let other = [
            bone("Root", 0),
            bone("Hip", 0),
            bone("Back", 1),
            bone("Leg", 1),
        ];
        assert!(!adopt_parents(&mut bones, &other));
        let damaged = [
            bone("Root", 0),
            bone("Hip", 2),
            bone("Spine", 1),
            bone("Leg", 1),
        ];
        assert!(!adopt_parents(&mut bones, &damaged));
        assert_eq!(parents(&bones), [0, 2, 1, 1]);
        assert!(adopt_parents(&mut bones, &good));
        assert_eq!(parents(&bones), [0, 0, 1, 1]);
    }

    #[test]
    fn skin_names_follow_the_player_classes() {
        assert_eq!(default_skin_name("mBotD", 0).as_deref(), Some("BotDBodyA"));
        assert_eq!(
            default_skin_name("mMenuNightFemaleB", 1).as_deref(),
            Some("NightFemaleBHeadA")
        );
        assert_eq!(default_skin_name("mBotD", 2), None);
        assert_eq!(default_skin_name("Other", 0), None);
    }

    /// Every player body in the real sample reads as a humanoid with sane
    /// skinning, and its animation set maps onto it (skips when the private
    /// archive map has no samples).
    #[test]
    fn reads_real_ue2_v94_player_bodies() {
        let (Some(path), Some(anims)) = (
            crate::test_support::archive_sample("ue2-v94/players"),
            crate::test_support::archive_sample("ue2-v94/player-anims"),
        ) else {
            return;
        };
        let (path, anims) = (path.path, anims.path);
        let (Ok(data), Ok(anim_data)) = (std::fs::read(&path), std::fs::read(&anims)) else {
            return;
        };
        let pkg = Package::parse(&data).expect("parse");
        let anim_pkg = Package::parse(&anim_data).expect("parse anims");
        let mut checked = 0;
        for export in pkg.exports.iter().filter(|e| is_mesh(&pkg, e)) {
            let name = &export.object_name;
            let c = read_character_named(&pkg, &data, Some(name)).expect(name);
            let mesh = &c.mesh;
            assert!(mesh.indices.len() > 300, "{name}");
            assert_eq!(c.skeleton.bones[0].name, "Bip01", "{name}");
            // Parent first, with one root: damaged links are mended.
            for (i, b) in c.skeleton.bones.iter().enumerate().skip(1) {
                assert!((0..i as i32).contains(&b.parent), "{name} bone {i}");
            }
            assert!(c.skeleton.bone_index("Bip01 Head").is_some(), "{name}");
            assert!(
                mesh.vertices.iter().all(|v| !v.influences.is_empty()),
                "{name}"
            );
            let top = mesh
                .vertices
                .iter()
                .map(|v| v.position[2])
                .fold(f32::MIN, f32::max);
            assert!((150.0..300.0).contains(&top), "{name} height {top}");
            let ext = c.external_animation.as_deref().expect("anim link");
            let (_, set) = ext.split_once('.').expect("Package.Object");
            let seqs = read_animation_set(&anim_pkg, &anim_data, set, &c.skeleton).expect(set);
            assert!(
                seqs.len() > 5 && seqs.iter().all(|s| !s.tracks.is_empty()),
                "{name}"
            );
            checked += 1;
        }
        assert_eq!(checked, 48);
    }
}
