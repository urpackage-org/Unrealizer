// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE1 `USkeletalMesh` deserialization (`SerializeSkelMesh1`, UEViewer
//! `UnMesh1.cpp`): packed int16 vertices, byte UVs, one weight per vertex, and
//! the embedded reference skeleton. The file keeps the ActorX axes (right-handed,
//! front -Y); the reader flips Y, as the `.psk` reader does, so the mesh enters IR
//! the way UE2 stores it: front +Y, turned to the engine's +X by `RotOrigin`.

use std::collections::HashMap;

use crate::assets::common::{export_reader, safe_vec_capacity, skip_state_frame, PkgReader};
use crate::error::{ParseError, Result};
use crate::games::catalog::{Title, UT99_PS2_MARKERS};
use crate::ir::mesh::LegacyMeshPlacement;
use crate::ir::{
    IrBone, IrInfluence, IrMeshMaterial, IrMeshSection, IrSkeletalMesh, IrSkeleton, IrVertex,
};
use crate::package::{EngineGeneration, ExportEntry, Package};

use super::{
    ensure_count, read_fbox, read_fname_text, read_fsphere, read_lazy_count, read_object_ref,
    skip_fixed, skip_property_list,
};

/// `FMeshWedge1`: a vertex reference with byte UVs.
pub(super) struct RawWedge {
    pub i_vertex: u16,
    pub u: u8,
    pub v: u8,
}

/// `FMeshFace`: three wedge indices + material slot.
pub(super) struct RawFace {
    pub i_wedge: [u16; 3],
    pub material_index: u16,
}

impl RawFace {
    pub(super) fn check_wedges(&self, len: usize) -> Result<()> {
        for index in self.i_wedge {
            if usize::from(index) >= len {
                return Err(ParseError::IndexOutOfRange {
                    offset: 0,
                    index: i64::from(index),
                    len,
                });
            }
        }
        Ok(())
    }
}

/// `FMeshMaterial`: poly flags + texture index.
pub(super) struct RawMaterial {
    pub poly_flags: u32,
    pub texture_index: i32,
}

/// `VBoneInfIndex`: per-bone weight grouping.
struct RawBoneInfIndex {
    weight_index: u16,
    number: u16,
    _detail_a: u16,
    _detail_b: u16,
}

/// `VBoneInfluence1`: one vertex/weight pair.
struct RawBoneInfluence {
    point_index: u16,
    bone_weight: u16,
}

/// UE1 packages (`v68/7+`, `v69/15+`) insert an extra compact index
/// after each skeletal animation group. Vertex meshes have a separate layout.
pub(super) fn is_ue1_extra_ci_anim_seq(pkg: &Package) -> bool {
    pkg.header.generation == EngineGeneration::Ue1
        && ((pkg.header.version == 68 && pkg.header.licensee_version >= 7)
            || (pkg.header.version == 69 && pkg.header.licensee_version >= 15))
}

/// Early UE2 `USkeletalMesh` Version `<= 1` stored in UE1-versioned packages:
/// UE1 v83 licensee 635+ and UE2-era v88..=94 licensee 4..=14 packages.
fn is_early_ue2_skeletal_mesh(pkg: &Package) -> bool {
    pkg.header.generation == EngineGeneration::Ue1
        && ((pkg.header.version == 83 && pkg.header.licensee_version >= 635)
            || (matches!(pkg.header.version, 88..=94)
                && matches!(pkg.header.licensee_version, 4..=14)))
}

/// Parse a UE1 `USkeletalMesh` export into IR, returning the mesh and the
/// package index of its referenced `UMeshAnimation` (0 = none).
pub(super) fn parse_skeletal_mesh(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    skinned: bool,
) -> Result<(IrSkeletalMesh, i32)> {
    if is_early_ue2_skeletal_mesh(pkg) {
        return parse_early_ue2_skeletal_mesh(pkg, export, data, skinned);
    }
    let mut r = export_reader(pkg, export, data)?;
    skip_state_frame(&mut r, export)?;
    let base = read_mesh_base(&mut r, pkg, true)?;
    let placement = LegacyMeshPlacement {
        origin: base.mesh_origin,
        rotation: base.rot_origin,
        scale: base.mesh_scale,
    };
    let textures = base.textures;
    let faces = base.faces;
    let wedges = base.wedges;
    let materials = base.materials;
    let special_verts = base.special_verts;

    // USkeletalMesh extras.
    let wedge2_count = r.read_array_count()?;
    skip_fixed(&mut r, wedge2_count, 10)?; // FMeshWedge = u16 + 2 * f32 (discarded)
    let points_count = ensure_count(r.read_array_count()?, "points")?;
    let mut points = Vec::with_capacity(safe_vec_capacity(points_count, r.remaining(), 12));
    for _ in 0..points_count {
        points.push(r.read_fvector()?);
    }
    let bones = read_ref_skeleton(&mut r, pkg)?;
    let influences = read_point_influences(&mut r, points.len(), skinned)?;
    let points2 = r.read_array_count()?;
    skip_fixed(&mut r, points2, 12)?;
    let _skeletal_depth = r.read_i32()?;
    let animation_ref = read_object_ref(&mut r)?;
    let _weapon_bone_index = r.read_i32()?;
    skip_fixed(&mut r, 1, 48)?; // WeaponAdjust FCoords = 4 * FVector

    for p in &mut points {
        p.y = -p.y;
    }

    let skeleton = build_skeleton(bones)?;
    let wedge_uvs: Vec<(usize, [f32; 2])> = wedges
        .iter()
        .map(|w| {
            (
                w.i_vertex as usize + special_verts as usize,
                [w.u as f32 / 255.0, w.v as f32 / 255.0],
            )
        })
        .collect();
    let mut mesh = assemble_skeletal_mesh(
        &export.object_name,
        skeleton,
        &points,
        &wedge_uvs,
        &faces,
        &influences,
        &materials,
        &textures,
    )?;
    mesh.legacy_placement = Some(placement);
    // UT99 shares its package header with PC. Look for PS2 disc markers
    // beside the package or one directory above it.
    if pkg.source_dir.as_deref().is_some_and(|dir| {
        dir.ancestors().take(2).any(|root| {
            UT99_PS2_MARKERS
                .iter()
                .any(|marker| root.join(marker).is_file())
        })
    }) {
        let [pitch, yaw, roll] = placement.rotation;
        let axes = crate::ir::math::rotator_axes(pitch, yaw, roll);
        let (min_z, max_z) =
            mesh.vertices
                .iter()
                .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), v| {
                    let offset = placement.scaled_offset(v.position);
                    let z = crate::ir::math::rotate_by_axes(&axes, offset)[2];
                    (lo.min(z), hi.max(z))
                });
        let drawn_height = max_z - min_z;
        mesh.meters_per_uu = crate::ir::meters_per_uu_for_title(Some(Title::Ut99Ps2), drawn_height)
            .unwrap_or(crate::ir::METERS_PER_UU_UE1_UE2);
    }
    Ok((mesh, animation_ref))
}

#[allow(clippy::too_many_arguments)]
fn assemble_skeletal_mesh(
    name: &str,
    skeleton: IrSkeleton,
    points: &[crate::package::primitives::FVector],
    wedge_uvs: &[(usize, [f32; 2])],
    faces: &[RawFace],
    influences: &[Vec<(usize, f32)>],
    materials: &[RawMaterial],
    textures: &[i32],
) -> Result<IrSkeletalMesh> {
    let mut mesh = IrSkeletalMesh::new(name.to_string());
    mesh.meters_per_uu = crate::ir::METERS_PER_UU_UE1_UE2;
    mesh.skeleton = skeleton;
    if !influences.is_empty() {
        check_expansion(
            wedge_uvs
                .iter()
                .filter_map(|(i, _)| influences.get(*i))
                .map(|v| v.len() as u64)
                .sum(),
        )?;
    }
    for &(point_index, uv) in wedge_uvs {
        let p = points.get(point_index).copied().unwrap_or_default();
        let mut vertex = IrVertex::new([p.x, p.y, p.z], uv);
        if let Some(infs) = influences.get(point_index) {
            for &(bone, weight) in infs {
                vertex.influences.push(IrInfluence {
                    bone: bone as u32,
                    weight,
                });
            }
        }
        mesh.add_vertex(vertex);
    }

    // Indices + sections grouped by material slot (mirror flips wedge[0]/[1]).
    let mut by_material: HashMap<u16, Vec<u32>> = HashMap::new();
    let mut order: Vec<u16> = Vec::new();
    for face in faces {
        face.check_wedges(wedge_uvs.len())?;
        let slot = by_material.entry(face.material_index).or_insert_with(|| {
            order.push(face.material_index);
            Vec::new()
        });
        slot.push(face.i_wedge[1] as u32);
        slot.push(face.i_wedge[0] as u32);
        slot.push(face.i_wedge[2] as u32);
    }
    let mut indices = Vec::new();
    for mat in order {
        let run = by_material.remove(&mat).unwrap_or_default();
        let first = indices.len() as u32;
        let count = run.len() as u32;
        indices.extend(run);
        mesh.sections.push(IrMeshSection {
            material_index: mat as i32,
            first_index: first,
            index_count: count,
        });
    }
    mesh.indices = indices;

    mesh.materials = materials
        .iter()
        .map(|m| IrMeshMaterial {
            poly_flags: m.poly_flags,
            texture_ref: textures.get(m.texture_index as usize).copied().unwrap_or(0),
            skin_index: m.texture_index,
        })
        .collect();

    Ok(mesh)
}

/// Early-UE2 `USkeletalMesh` Version `<= 1` (`UpgradeMesh()`): omits `ULodMesh::Version`
/// and rebuilds skin geometry from `Points2`, float-UV `Wedges`, `Faces`, and weight tables.
fn parse_early_ue2_skeletal_mesh(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    skinned: bool,
) -> Result<(IrSkeletalMesh, i32)> {
    let mut r = export_reader(pkg, export, data)?;
    skip_state_frame(&mut r, export)?;
    skip_property_list(&mut r, pkg)?;
    let _bbox = read_fbox(&mut r)?;
    let _sphere = read_fsphere(&mut r)?;

    // ULodMesh v0 (no Version int32 before VertexCount).
    let _vertex_count = r.read_i32()?;
    let verts_count = r.read_array_count()?;
    skip_fixed(&mut r, verts_count, 4)?;
    let tri2_count = r.read_array_count()?;
    skip_fixed(&mut r, tri2_count, 16)?;
    let textures = read_object_ref_array(&mut r)?;
    let scale = r.read_fvector()?;
    let origin = r.read_fvector()?;
    let rotation = r.read_frotator()?;
    let cpt = r.read_array_count()?;
    skip_fixed(&mut r, cpt, 2)?;
    let fl = r.read_array_count()?;
    skip_fixed(&mut r, fl, 2)?;
    let faces = read_faces(&mut r)?;
    let cwt = r.read_array_count()?;
    skip_fixed(&mut r, cwt, 2)?;
    let float_wedges = read_float_wedges(&mut r)?;
    let materials = read_early_ue2_materials(&mut r, pkg.header.version >= 88)?;
    skip_fixed(&mut r, 6, 4)?; // MeshScaleMax..LODZDisplace
    if pkg.header.version >= 88 {
        let sf = r.read_array_count()?;
        skip_fixed(&mut r, sf, 26)?;
        let sv = r.read_array_count()?;
        skip_fixed(&mut r, sv, 2)?;
    }

    let points_count = ensure_count(r.read_array_count()?, "points2")?;
    let mut points = Vec::with_capacity(safe_vec_capacity(points_count, r.remaining(), 12));
    for _ in 0..points_count {
        let mut p = r.read_fvector()?;
        p.y = -p.y;
        points.push(p);
    }
    let bones = read_ref_skeleton(&mut r, pkg)?;
    let skeleton = build_skeleton(bones)?;

    let (animation_ref, influences) = if pkg.header.version == 83 {
        let influences = read_point_influences(&mut r, points.len(), skinned)?;
        let anim_ref = if r.remaining() > 0 {
            read_object_ref(&mut r)?
        } else {
            0
        };
        (anim_ref, influences)
    } else {
        let anim_ref = read_object_ref(&mut r)?;
        let _skeletal_depth = r.read_i32()?;
        let weight_indices = read_vweight_indices(&mut r)?;
        let bone_influences = read_vbone_influences(&mut r)?;
        (
            anim_ref,
            if skinned {
                build_upgrade_influences(&weight_indices, &bone_influences, points.len())?
            } else {
                Vec::new()
            },
        )
    };

    // UE1 v83 licensee 635+ writes 0..255 coordinates inside f32 wedge UVs; v88+ writes 0..1.
    let uv_scale = if pkg.header.version == 83 {
        1.0 / 255.0
    } else {
        1.0
    };
    let wedge_uvs: Vec<(usize, [f32; 2])> = float_wedges
        .into_iter()
        .map(|(v, u, v_coord)| (v as usize, [u * uv_scale, v_coord * uv_scale]))
        .collect();

    let mut mesh = assemble_skeletal_mesh(
        &export.object_name,
        skeleton,
        &points,
        &wedge_uvs,
        &faces,
        &influences,
        &materials,
        &textures,
    )?;
    mesh.legacy_placement = Some(LegacyMeshPlacement {
        origin: [origin.x, origin.y, origin.z],
        rotation: [rotation.pitch, rotation.yaw, rotation.roll],
        scale: [scale.x, scale.y, scale.z],
    });
    Ok((mesh, animation_ref))
}

/// `FMeshTri` (old `UMesh` triangles): vertex indices, byte UVs, flags,
/// texture slot.
pub(super) struct RawTri {
    pub i_vertex: [u16; 3],
    pub uv: [[u8; 2]; 3],
    pub poly_flags: u32,
    pub texture_index: i32,
}

/// `FMeshAnimSeq`: a named run of mesh frames.
pub(super) struct RawAnimSeq {
    pub name: String,
    pub start_frame: i32,
    pub num_frames: i32,
    pub rate: f32,
}

/// The `UMesh` (+ optional `ULodMesh`) fields shared by UE1 `Mesh`,
/// `LodMesh` and `SkeletalMesh` exports (UEViewer `SerializeLodMesh1`,
/// SurrealEngine `UMesh::Load` / `ULodMesh::Load`).
pub(super) struct MeshBase {
    /// Packed `FMeshVert` words (X:11, Y:11, Z:10 signed), `anim_frames *
    /// frame_verts` of them.
    pub verts: Vec<u32>,
    pub tris: Vec<RawTri>,
    pub anim_seqs: Vec<RawAnimSeq>,
    pub textures: Vec<i32>,
    pub frame_verts: i32,
    pub anim_frames: i32,
    pub mesh_scale: [f32; 3],
    pub mesh_origin: [f32; 3],
    pub rot_origin: [i32; 3],
    /// `ULodMesh` only (empty for plain `Mesh`).
    pub faces: Vec<RawFace>,
    pub wedges: Vec<RawWedge>,
    pub materials: Vec<RawMaterial>,
    pub special_verts: i32,
}

/// Read `UObject` + `UPrimitive` + `UMesh`, and the `ULodMesh` tail when
/// `lod` is set, leaving the reader at the first subclass field. Applies
/// `RemapAnimVerts` so `verts` is always `anim_frames * frame_verts` long.
pub(super) fn read_mesh_base(r: &mut PkgReader<'_>, pkg: &Package, lod: bool) -> Result<MeshBase> {
    read_mesh_base_layout(r, pkg, lod, is_ue1_extra_ci_anim_seq(pkg))
}

pub(super) fn vertex_extra_group_index(pkg: &Package) -> bool {
    is_ue1_extra_ci_anim_seq(pkg)
        && !(pkg.header.version == 68 && matches!(pkg.header.licensee_version, 7 | 15))
}

pub(super) fn read_mesh_base_layout(
    r: &mut PkgReader<'_>,
    pkg: &Package,
    lod: bool,
    extra: bool,
) -> Result<MeshBase> {
    // UObject::Serialize: script-property tag list.
    skip_property_list(r, pkg)?;
    // UPrimitive::Serialize: bounding box + sphere.
    let _bounding_box = read_fbox(r)?;
    let _bounding_sphere = read_fsphere(r)?;
    if is_early_1997_mesh(pkg) {
        return read_early_1997_mesh(r, pkg);
    }

    let vert_count = ensure_count(read_lazy_count(r)?, "verts")?;
    let mut verts = Vec::with_capacity(safe_vec_capacity(vert_count, r.remaining(), 4));
    for _ in 0..vert_count {
        verts.push(r.read_u32()?);
    }
    let tri_count = ensure_count(read_lazy_count(r)?, "tris")?;
    let mut tris = Vec::with_capacity(safe_vec_capacity(tri_count, r.remaining(), 20));
    for _ in 0..tri_count {
        let i_vertex = [r.read_u16()?, r.read_u16()?, r.read_u16()?];
        let mut uv = [[0u8; 2]; 3];
        for corner in &mut uv {
            *corner = [r.read_u8()?, r.read_u8()?];
        }
        tris.push(RawTri {
            i_vertex,
            uv,
            poly_flags: r.read_u32()?,
            texture_index: r.read_i32()?,
        });
    }
    let anim_seqs = read_anim_seqs(r, pkg, extra)?;
    let connects = read_lazy_count(r)?;
    skip_fixed(r, connects, 8)?; // FMeshVertConnect = 2 * i32

    // UPrimitive fields serialized again.
    let _bounding_box2 = read_fbox(r)?;
    let _bounding_sphere2 = read_fsphere(r)?;

    let vert_links = read_lazy_count(r)?;
    skip_fixed(r, vert_links, 4)?;
    let textures = read_object_ref_array(r)?;

    let boxes = r.read_array_count()?;
    skip_fixed(r, boxes, 25)?; // FBox = 2 * FVector + byte
    let spheres = r.read_array_count()?;
    let sphere_size = if r.version > 61 { 16 } else { 12 };
    skip_fixed(r, spheres, sphere_size)?; // FSphere = FVector (+ float)

    let frame_verts = r.read_i32()?;
    let anim_frames = r.read_i32()?;
    let _and_flags = r.read_u32()?;
    let _or_flags = r.read_u32()?;
    let s = r.read_fvector()?;
    let o = r.read_fvector()?;
    let rot = r.read_frotator()?;
    let _cur_poly = r.read_i32()?;
    let _cur_vertex = r.read_i32()?;

    // Texture LOD (version 65 scalar, 66+ array).
    if r.version == 65 {
        let _lod = r.read_f32()?;
    } else if r.version >= 66 {
        let lod_count = r.read_array_count()?;
        skip_fixed(r, lod_count, 4)?;
    }

    let mut base = MeshBase {
        verts,
        tris,
        anim_seqs,
        textures,
        frame_verts,
        anim_frames,
        mesh_scale: [s.x, s.y, s.z],
        mesh_origin: [o.x, o.y, o.z],
        rot_origin: [rot.pitch, rot.yaw, rot.roll],
        faces: Vec::new(),
        wedges: Vec::new(),
        materials: Vec::new(),
        special_verts: 0,
    };
    if !lod {
        return Ok(base);
    }

    // ULodMesh fields.
    let _collapse_point_thus = read_u16_array(r)?;
    let _face_level = read_u16_array(r)?;
    base.faces = read_faces(r)?;
    let _collapse_wedge_thus = read_u16_array(r)?;
    base.wedges = read_wedges(r)?;
    base.materials = read_materials(r)?;
    let _special_faces = read_faces(r)?;
    let _model_verts = r.read_i32()?;
    base.special_verts = r.read_i32()?;
    let _mesh_scale_max = r.read_f32()?;
    let _lod_hysteresis = r.read_f32()?;
    let _lod_strength = r.read_f32()?;
    let _lod_min_verts = r.read_i32()?;
    let _lod_morph = r.read_f32()?;
    let _lod_z_displace = r.read_f32()?;
    let remap_anim_verts = read_u16_array(r)?;
    let old_frame_verts = r.read_i32()?;

    // RemapAnimVerts: frames were stored with `old_frame_verts` per frame and
    // need reordering into `frame_verts` per frame (UEViewer RemapVerts).
    if !remap_anim_verts.is_empty() && !base.verts.is_empty() {
        let frame_verts =
            usize::try_from(base.frame_verts).map_err(|_| ParseError::InvalidData {
                offset: r.pos(),
                message: format!("negative frame_verts {}", base.frame_verts),
            })?;
        let anim_frames =
            usize::try_from(base.anim_frames).map_err(|_| ParseError::InvalidData {
                offset: r.pos(),
                message: format!("negative anim_frames {}", base.anim_frames),
            })?;
        let old = usize::try_from(old_frame_verts).map_err(|_| ParseError::InvalidData {
            offset: r.pos(),
            message: format!("negative old_frame_verts {old_frame_verts}"),
        })?;
        let total = frame_verts
            .checked_mul(anim_frames)
            .filter(|&n| n <= 4_000_000)
            .ok_or_else(|| ParseError::InvalidData {
                offset: r.pos(),
                message: format!(
                    "implausible RemapAnimVerts dimensions {frame_verts}x{anim_frames}"
                ),
            })?;
        if anim_frames > 0 && frame_verts > remap_anim_verts.len() {
            return Err(ParseError::InvalidData {
                offset: r.pos(),
                message: format!(
                    "RemapAnimVerts map length {} < frame_verts {frame_verts}",
                    remap_anim_verts.len()
                ),
            });
        }
        if anim_frames > 0
            && frame_verts > 0
            && (anim_frames - 1)
                .checked_mul(old)
                .is_none_or(|last_base| last_base >= base.verts.len())
        {
            return Err(ParseError::InvalidData {
                offset: r.pos(),
                message: format!(
                    "RemapAnimVerts frame stride {old}x{anim_frames} exceeds verts ({})",
                    base.verts.len()
                ),
            });
        }
        let mut remapped = Vec::with_capacity(total.min(65_536));
        for frame in 0..anim_frames {
            for &remap in remap_anim_verts.iter().take(frame_verts) {
                let src = frame.saturating_mul(old).saturating_add(remap as usize);
                remapped.push(*base.verts.get(src).ok_or_else(|| ParseError::InvalidData {
                    offset: r.pos(),
                    message: format!("RemapAnimVerts index {src} out of range"),
                })?);
            }
        }
        base.verts = remapped;
    }

    if lod
        && base.verts.is_empty()
        && base.faces.is_empty()
        && base.frame_verts > 0
        && base.anim_frames > 0
        && r.remaining() > 0
    {
        read_dreamcast_lod_tail(r, &mut base)?;
    }

    Ok(base)
}

/// UE1 `v35` `UMesh`, before the retail layout that `v42`
/// (v35..v42 packages) already uses. No `v36..=41` mesh samples exist.
fn is_early_1997_mesh(pkg: &Package) -> bool {
    pkg.header.generation == EngineGeneration::Ue1 && pkg.header.version < 42
}

/// UE1 `v35` `UMesh` body after `UPrimitive`: the Unrealfile per-object databases
/// (`UMeshVerts`, `UMeshTris`, ...) inlined as plain `TArray`s. `FMeshTri` is
/// 16 bytes (`iVertex[3]`, `Type`, `Color`, `Tex[3]`, `TextureNum`, `Flags`),
/// `FMeshAnimSeq` is `Name, u16 StartFrame, u16 NumFrames, u16 StartNotify,
/// u16 NumNotifys, f32 Rate`, a per-frame `FBox` array replaces the bounding
/// box/sphere pair, and the `FMeshAnimNotify` array follows `Textures`.
fn read_early_1997_mesh(r: &mut PkgReader<'_>, pkg: &Package) -> Result<MeshBase> {
    let vert_count = ensure_count(r.read_array_count()?, "verts")?;
    let mut verts = Vec::with_capacity(safe_vec_capacity(vert_count, r.remaining(), 4));
    for _ in 0..vert_count {
        verts.push(r.read_u32()?);
    }
    let tri_count = ensure_count(r.read_array_count()?, "tris")?;
    let mut tris = Vec::with_capacity(safe_vec_capacity(tri_count, r.remaining(), 16));
    for _ in 0..tri_count {
        tris.extend(read_early_1997_tri(r)?);
    }
    let seq_count = ensure_count(r.read_array_count()?, "anim seqs")?;
    let mut anim_seqs = Vec::with_capacity(safe_vec_capacity(seq_count, r.remaining(), 13));
    for _ in 0..seq_count {
        let name = read_fname_text(r, pkg)?;
        let start_frame = i32::from(r.read_u16()?);
        let num_frames = i32::from(r.read_u16()?);
        let _start_notify = r.read_u16()?;
        let _num_notifys = r.read_u16()?;
        let rate = r.read_f32()?;
        anim_seqs.push(RawAnimSeq {
            name,
            start_frame,
            num_frames,
            rate,
        });
    }
    let connects = r.read_array_count()?;
    skip_fixed(r, connects, 8)?; // FMeshVertConnect = 2 * i32
    let frame_bounds = r.read_array_count()?;
    skip_fixed(r, frame_bounds, 25)?; // FBox per animation frame
    let vert_links = r.read_array_count()?;
    skip_fixed(r, vert_links, 4)?;
    let textures = read_object_ref_array(r)?;
    let notify_count = ensure_count(r.read_array_count()?, "notifies")?;
    for _ in 0..notify_count {
        let _time = r.read_f32()?;
        let _function = read_fname_text(r, pkg)?;
    }

    let frame_verts = r.read_i32()?;
    let anim_frames = r.read_i32()?;
    let _and_flags = r.read_u32()?;
    let _or_flags = r.read_u32()?;
    let s = r.read_fvector()?;
    let o = r.read_fvector()?;
    let rot = r.read_frotator()?;
    let _cur_poly = r.read_i32()?;
    let _cur_vertex = r.read_i32()?;
    Ok(MeshBase {
        verts,
        tris,
        anim_seqs,
        textures,
        frame_verts,
        anim_frames,
        mesh_scale: [s.x, s.y, s.z],
        mesh_origin: [o.x, o.y, o.z],
        rot_origin: [rot.pitch, rot.yaw, rot.roll],
        faces: Vec::new(),
        wedges: Vec::new(),
        materials: Vec::new(),
        special_verts: 0,
    })
}

/// One 16-byte 1997 `FMeshTri` (Unrealfile and `v35`), or `None`
/// for the `.3d` weapon placeholder triangle.
pub(super) fn read_early_1997_tri(r: &mut PkgReader<'_>) -> Result<Option<RawTri>> {
    use crate::ir::material::{PF_MASKED, PF_TRANSLUCENT, PF_TWO_SIDED};

    let i_vertex = [r.read_u16()?, r.read_u16()?, r.read_u16()?];
    let tri_type = r.read_u8()?;
    let _color = r.read_u8()?;
    let mut uv = [[0u8; 2]; 3];
    for corner in &mut uv {
        *corner = [r.read_u8()?, r.read_u8()?];
    }
    let texture_index = i32::from(r.read_u8()?);
    let _flags = r.read_u8()?;
    if tri_type == 8 {
        // `.3d` MTT_Placeholder: the invisible weapon-attachment triangle.
        return Ok(None);
    }
    // EMeshTriFlags: 2 = MT_Transparent, 3 = MT_Masked (drawn two-sided).
    let poly_flags = match tri_type {
        2 => PF_TRANSLUCENT,
        3 => PF_MASKED | PF_TWO_SIDED,
        _ => 0,
    };
    Ok(Some(RawTri {
        i_vertex,
        uv,
        poly_flags,
        texture_index,
    }))
}

/// Sign-extend the low `bits` of `val` into `i32`.
fn sbits(val: u32, bits: u32) -> i32 {
    let mask = (1u32 << bits) - 1;
    let sign = 1u32 << (bits - 1);
    let masked = val & mask;
    if masked & sign != 0 {
        masked as i32 - (1i32 << bits)
    } else {
        masked as i32
    }
}

/// Secret Level's UT99 Dreamcast `ULodMesh` tail: triangle strips, delta/bit-15
/// compressed frame vertices, per-frame offsets, and strip corner UVs.
fn read_dreamcast_lod_tail(r: &mut PkgReader<'_>, base: &mut MeshBase) -> Result<()> {
    let frame_verts = base.frame_verts as usize;
    let anim_frames = base.anim_frames as usize;
    let total_verts = frame_verts
        .checked_mul(anim_frames)
        .filter(|&n| n <= 1_000_000)
        .ok_or_else(|| ParseError::InvalidData {
            offset: r.pos(),
            message: format!("implausible Dreamcast LodMesh size ({frame_verts}x{anim_frames})"),
        })?;

    let strip_count = ensure_count(r.read_array_count()?, "dc strips")?;
    let mut strips = Vec::with_capacity(strip_count.min(65_536));
    for _ in 0..strip_count {
        let mat_idx = r.read_u16()?;
        let _flags = r.read_u16()?;
        let first_index = r.read_u16()?;
        let count = r.read_u16()?;
        strips.push((mat_idx, first_index, count));
    }

    let index_count = ensure_count(r.read_array_count()?, "dc strip indices")?;
    let mut strip_indices = Vec::with_capacity(index_count.min(65_536));
    for _ in 0..index_count {
        strip_indices.push(r.read_u16()?);
    }

    let cvert_count = ensure_count(r.read_array_count()?, "dc compressed verts")?;
    let mut compressed_verts = Vec::with_capacity(cvert_count.min(65_536));
    for _ in 0..cvert_count {
        compressed_verts.push(r.read_u16()?);
    }

    let offset_count = ensure_count(r.read_array_count()?, "dc frame offsets")?;
    if offset_count != anim_frames {
        return Err(ParseError::InvalidData {
            offset: r.pos(),
            message: format!(
                "Dreamcast LodMesh has {offset_count} frame offsets, expected {anim_frames}"
            ),
        });
    }
    let mut frame_offsets = Vec::with_capacity(offset_count.min(65_536));
    for _ in 0..offset_count {
        frame_offsets.push(r.read_u32()? as usize);
    }

    let uv_count = ensure_count(r.read_array_count()?, "dc strip uvs")?;
    if uv_count != strip_indices.len() {
        return Err(ParseError::InvalidData {
            offset: r.pos(),
            message: format!(
                "Dreamcast LodMesh has {uv_count} strip UVs, expected {}",
                strip_indices.len()
            ),
        });
    }
    let mut strip_uvs = Vec::with_capacity(uv_count.min(65_536));
    for _ in 0..uv_count {
        strip_uvs.push([r.read_u8()?, r.read_u8()?]);
    }

    let mut verts = Vec::with_capacity(total_verts.min(262_144));
    for f in 0..anim_frames {
        let start = frame_offsets[f];
        let end = frame_offsets
            .get(f + 1)
            .copied()
            .unwrap_or(compressed_verts.len());
        let seg = compressed_verts
            .get(start..end)
            .ok_or_else(|| ParseError::InvalidData {
                offset: r.pos(),
                message: format!(
                    "Dreamcast frame {f} slice {start}..{end} out of range ({})",
                    compressed_verts.len()
                ),
            })?;
        let mut i = 0usize;
        let mut prev = (0i32, 0i32, 0i32);
        for _ in 0..frame_verts {
            let w0 = *seg.get(i).ok_or_else(|| ParseError::InvalidData {
                offset: r.pos(),
                message: format!("Dreamcast frame {f} ended early at {i}"),
            })?;
            let cur = if w0 & 0x8000 != 0 {
                let dx = sbits(((w0 >> 10) & 0x1F) as u32, 5);
                let dy = sbits(((w0 >> 5) & 0x1F) as u32, 5);
                let dz = sbits((w0 & 0x1F) as u32, 5);
                i += 1;
                (prev.0 + dx, prev.1 + dy, prev.2 + dz)
            } else {
                let w1 = *seg.get(i + 1).ok_or_else(|| ParseError::InvalidData {
                    offset: r.pos(),
                    message: format!("Dreamcast frame {f} truncated 31-bit vertex at {i}"),
                })?;
                let val = ((w0 as u32) << 16) | (w1 as u32);
                let x = sbits((val >> 21) & 0x3FF, 10) * 2;
                let y = sbits((val >> 10) & 0x7FF, 11);
                let z = sbits(val & 0x3FF, 10);
                i += 2;
                (x, y, z)
            };
            prev = cur;
            let packed = ((cur.0 as u32) & 0x7FF)
                | (((cur.1 as u32) & 0x7FF) << 11)
                | (((cur.2 as u32) & 0x3FF) << 22);
            verts.push(packed);
        }
    }

    let mut wedge_map: HashMap<(u16, u8, u8), u16> = HashMap::new();
    let mut wedges = Vec::new();
    let mut corner_wedges = Vec::with_capacity(strip_indices.len());
    for (&vi, &[u, v]) in strip_indices.iter().zip(strip_uvs.iter()) {
        if vi as usize >= frame_verts {
            return Err(ParseError::InvalidData {
                offset: r.pos(),
                message: format!("Dreamcast strip vertex index {vi} out of range ({frame_verts})"),
            });
        }
        let wedge_id = match wedge_map.get(&(vi, u, v)) {
            Some(&id) => id,
            None => {
                let id = u16::try_from(wedges.len()).map_err(|_| ParseError::InvalidData {
                    offset: r.pos(),
                    message: "Dreamcast LodMesh exceeds 65535 unique wedges".into(),
                })?;
                wedge_map.insert((vi, u, v), id);
                wedges.push(RawWedge { i_vertex: vi, u, v });
                id
            }
        };
        corner_wedges.push(wedge_id);
    }

    let mut faces = Vec::new();
    for (mat_idx, first_index, count) in strips {
        let first = first_index as usize;
        let len = count as usize;
        let end = first
            .checked_add(len)
            .ok_or_else(|| ParseError::InvalidData {
                offset: r.pos(),
                message: "Dreamcast strip span overflows usize".into(),
            })?;
        if end > corner_wedges.len() {
            return Err(ParseError::InvalidData {
                offset: r.pos(),
                message: format!(
                    "Dreamcast strip span {first}..{end} out of range ({})",
                    corner_wedges.len()
                ),
            });
        }
        for k in 0..len.saturating_sub(2) {
            let a = corner_wedges[first + k];
            let b = corner_wedges[first + k + 1];
            let c = corner_wedges[first + k + 2];
            if a == b || b == c || a == c {
                continue;
            }
            let i_wedge = if k % 2 == 0 { [a, b, c] } else { [a, c, b] };
            faces.push(RawFace {
                i_wedge,
                material_index: mat_idx,
            });
        }
    }

    base.verts = verts;
    base.wedges = wedges;
    base.faces = faces;
    // Dreamcast strip indices already address 0..FrameVerts directly (including
    // any leading SpecialVerts weapon-triangle slots).
    base.special_verts = 0;
    Ok(())
}

fn read_anim_seqs(
    r: &mut PkgReader<'_>,
    pkg: &Package,
    ue1_extra_seq_byte: bool,
) -> Result<Vec<RawAnimSeq>> {
    let count = ensure_count(r.read_array_count()?, "anim seqs")?;
    let mut out = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), 14));
    for _ in 0..count {
        let name = read_fname_text(r, pkg)?;
        let _group = read_fname_text(r, pkg)?; // UE1 stores a single group FName
        if ue1_extra_seq_byte {
            // UE1 packages (`v68/7+`, `v69/15+`) write one extra compact index after Group.
            let _extra = r.read_compact_index()?;
        }
        let start_frame = r.read_i32()?;
        let num_frames = r.read_i32()?;
        let notify_count = ensure_count(r.read_array_count()?, "notifies")?;
        for _ in 0..notify_count {
            let _time = r.read_f32()?;
            let _function = read_fname_text(r, pkg)?;
        }
        let rate = r.read_f32()?;
        out.push(RawAnimSeq {
            name,
            start_frame,
            num_frames,
            rate,
        });
    }
    Ok(out)
}

fn read_object_ref_array(r: &mut PkgReader<'_>) -> Result<Vec<i32>> {
    let count = ensure_count(r.read_array_count()?, "textures")?;
    let mut out = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), 1));
    for _ in 0..count {
        out.push(read_object_ref(r)?);
    }
    Ok(out)
}

fn read_u16_array(r: &mut PkgReader<'_>) -> Result<Vec<u16>> {
    let count = ensure_count(r.read_array_count()?, "u16 array")?;
    let mut out = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), 2));
    for _ in 0..count {
        out.push(r.read_u16()?);
    }
    Ok(out)
}

fn read_faces(r: &mut PkgReader<'_>) -> Result<Vec<RawFace>> {
    let count = ensure_count(r.read_array_count()?, "faces")?;
    let mut out = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), 8));
    for _ in 0..count {
        out.push(RawFace {
            i_wedge: [r.read_u16()?, r.read_u16()?, r.read_u16()?],
            material_index: r.read_u16()?,
        });
    }
    Ok(out)
}

fn read_wedges(r: &mut PkgReader<'_>) -> Result<Vec<RawWedge>> {
    let count = ensure_count(r.read_array_count()?, "wedges")?;
    let mut out = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), 4));
    for _ in 0..count {
        out.push(RawWedge {
            i_vertex: r.read_u16()?,
            u: r.read_u8()?,
            v: r.read_u8()?,
        });
    }
    Ok(out)
}

fn read_materials(r: &mut PkgReader<'_>) -> Result<Vec<RawMaterial>> {
    let count = ensure_count(r.read_array_count()?, "materials")?;
    let mut out = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), 8));
    for _ in 0..count {
        out.push(RawMaterial {
            poly_flags: r.read_u32()?,
            texture_index: r.read_i32()?,
        });
    }
    Ok(out)
}

fn read_ref_skeleton(r: &mut PkgReader<'_>, pkg: &Package) -> Result<Vec<IrBone>> {
    let count = ensure_count(r.read_array_count()?, "ref skeleton")?;
    let mut bones = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), 53));
    for i in 0..count {
        let name = read_fname_text(r, pkg)?;
        let _flags = r.read_u32()?;
        // VJointPos: orientation + position + length + size.
        let mut orientation = r.read_fquat()?;
        let mut position = r.read_fvector()?;
        let _length = r.read_f32()?;
        let _size = r.read_fvector()?;
        let _num_children = r.read_i32()?;
        let parent_index = r.read_i32()?;

        // The same Y flip as the points.
        position.y = -position.y;
        orientation.y = -orientation.y;
        orientation.w = -orientation.w;

        // UE1 root bone is index 0 with ParentIndex == 0 (self-reference).
        let parent = if i == 0 { -1 } else { parent_index };
        let mut bone = IrBone::new(name, parent);
        bone.bind_translation = [position.x, position.y, position.z];
        // Undo the stored child conjugation (keyed on bone index i > 0) for Standard IR.
        let q = orientation;
        bone.bind_rotation = if i > 0 {
            [-q.x, -q.y, -q.z, q.w]
        } else {
            [q.x, q.y, q.z, q.w]
        };
        bones.push(bone);
    }
    Ok(bones)
}

fn read_point_influences(
    r: &mut PkgReader<'_>,
    points: usize,
    skinned: bool,
) -> Result<Vec<Vec<(usize, f32)>>> {
    if !skinned {
        // Static actors need neither bone groups nor their weights.
        for stride in [8, 4] {
            let count = r.read_array_count()?;
            skip_fixed(r, count, stride)?;
        }
        return Ok(Vec::new());
    }
    let groups = read_bone_inf_index_array(r)?;
    let weights = read_bone_influence_array(r)?;
    build_influences(&groups, &weights, points)
}

// Both repeated weight ranges and repeated wedges can multiply a small input.
fn check_expansion(count: u64) -> Result<()> {
    const LIMIT: u64 = 4_000_000;
    if count > LIMIT {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("too many expanded influences ({count}, limit {LIMIT})"),
        });
    }
    Ok(())
}

fn read_bone_inf_index_array(r: &mut PkgReader<'_>) -> Result<Vec<RawBoneInfIndex>> {
    let count = ensure_count(r.read_array_count()?, "bone inf index")?;
    let mut out = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), 8));
    for _ in 0..count {
        out.push(RawBoneInfIndex {
            weight_index: r.read_u16()?,
            number: r.read_u16()?,
            _detail_a: r.read_u16()?,
            _detail_b: r.read_u16()?,
        });
    }
    Ok(out)
}

fn read_bone_influence_array(r: &mut PkgReader<'_>) -> Result<Vec<RawBoneInfluence>> {
    let count = ensure_count(r.read_array_count()?, "bone influences")?;
    let mut out = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), 4));
    for _ in 0..count {
        out.push(RawBoneInfluence {
            point_index: r.read_u16()?,
            bone_weight: r.read_u16()?,
        });
    }
    Ok(out)
}

fn build_skeleton(bones: Vec<IrBone>) -> Result<IrSkeleton> {
    let mut skeleton = IrSkeleton::new();
    for bone in bones {
        skeleton.add_bone(bone);
    }
    Ok(skeleton)
}

/// Expand the per-bone `VBoneInfIndex` groupings into all `(bone, weight)`
/// influences per point.
fn build_influences(
    idx: &[RawBoneInfIndex],
    weights: &[RawBoneInfluence],
    point_count: usize,
) -> Result<Vec<Vec<(usize, f32)>>> {
    check_expansion(idx.iter().map(|bi| u64::from(bi.number)).sum())?;
    let mut out = vec![Vec::new(); point_count];
    for (bone, bi) in idx.iter().enumerate() {
        if bi.number == 0 {
            continue;
        }
        for j in 0..bi.number as usize {
            let wi = bi.weight_index as usize + j;
            let w = weights.get(wi).ok_or_else(|| ParseError::InvalidData {
                offset: 0,
                message: format!("bone influence index {wi} out of range"),
            })?;
            let point = w.point_index as usize;
            if point < point_count {
                out[point].push((bone, w.bone_weight as f32 / 65535.0));
            }
        }
    }
    Ok(out)
}

fn read_float_wedges(r: &mut PkgReader<'_>) -> Result<Vec<(u16, f32, f32)>> {
    let count = ensure_count(r.read_array_count()?, "wedges")?;
    let mut out = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), 10));
    for _ in 0..count {
        out.push((r.read_u16()?, r.read_f32()?, r.read_f32()?));
    }
    Ok(out)
}

fn read_early_ue2_materials(r: &mut PkgReader<'_>, has_pad: bool) -> Result<Vec<RawMaterial>> {
    let item_size = if has_pad { 12 } else { 8 };
    let count = ensure_count(r.read_array_count()?, "materials")?;
    let mut out = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), item_size));
    for _ in 0..count {
        let poly_flags = r.read_u32()?;
        let texture_index = r.read_i32()?;
        if has_pad {
            let _pad = r.read_u32()?;
        }
        out.push(RawMaterial {
            poly_flags,
            texture_index,
        });
    }
    Ok(out)
}

fn read_vweight_indices(r: &mut PkgReader<'_>) -> Result<Vec<(Vec<u16>, i32)>> {
    let count = ensure_count(r.read_array_count()?, "weight indices")?;
    let mut out = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), 5));
    for _ in 0..count {
        let indices = read_u16_array(r)?;
        let start = r.read_i32()?;
        out.push((indices, start));
    }
    Ok(out)
}

fn read_vbone_influences(r: &mut PkgReader<'_>) -> Result<Vec<(u16, u16)>> {
    let count = ensure_count(r.read_array_count()?, "bone influences")?;
    let mut out = Vec::with_capacity(safe_vec_capacity(count, r.remaining(), 4));
    for _ in 0..count {
        out.push((r.read_u16()?, r.read_u16()?));
    }
    Ok(out)
}

fn build_upgrade_influences(
    weight_indices: &[(Vec<u16>, i32)],
    bone_influences: &[(u16, u16)],
    point_count: usize,
) -> Result<Vec<Vec<(usize, f32)>>> {
    check_expansion(
        weight_indices
            .iter()
            .enumerate()
            .map(|(i, (points, _))| (i as u64 + 1) * points.len() as u64)
            .sum(),
    )?;
    let mut out = vec![Vec::new(); point_count];
    for (i, (point_indices, start_inf)) in weight_indices.iter().enumerate() {
        let mut idx = (*start_inf).max(0) as usize;
        for &point in point_indices {
            let pt = point as usize;
            for _ in 0..=i {
                let &(bone_weight, bone_index) =
                    bone_influences
                        .get(idx)
                        .ok_or_else(|| ParseError::InvalidData {
                            offset: 0,
                            message: format!("bone influence index {idx} out of range"),
                        })?;
                idx += 1;
                if pt < point_count {
                    out[pt].push((bone_index as usize, bone_weight as f32 / 65535.0));
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::{EngineGeneration, Package, PackageHeader};

    fn dummy_ue1_v69() -> Package {
        Package {
            header: PackageHeader {
                tag: 0,
                generation: EngineGeneration::Ue1,
                version: 69,
                licensee_version: 0,
                legacy_file_version: 0,
                file_version_ue4: 0,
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
                soft_object_path_count: 0,
                unversioned: false,
            },
            names: Vec::new(),
            imports: Vec::new(),
            exports: Vec::new(),
            reverse_bytes: false,
            source_dir: None,
        }
    }

    fn pack_compact_idx(v: i32) -> Vec<u8> {
        let mut out = Vec::new();
        let neg = v < 0;
        let mut val = v.unsigned_abs();
        let mut b0 = (val & 0x3F) as u8;
        if neg {
            b0 |= 0x80;
        }
        val >>= 6;
        if val > 0 {
            b0 |= 0x40;
        }
        out.push(b0);
        while val > 0 {
            let mut b = (val & 0x7F) as u8;
            val >>= 7;
            if val > 0 {
                b |= 0x80;
            }
            out.push(b);
        }
        out
    }

    #[test]
    fn reads_dreamcast_lod_tail_with_full_and_delta_verts() {
        let pkg = dummy_ue1_v69();

        let mut buf = Vec::new();
        // 1 strip of 4 indices (2 triangles) at material 0
        buf.extend(pack_compact_idx(1));
        for v in [0u16, 0, 0, 4] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        // strip_indices: [0, 1, 2, 3]
        buf.extend(pack_compact_idx(4));
        for v in [0u16, 1, 2, 3] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        // compressed_verts for 1 frame of 4 verts:
        // v0 full (x=4 => raw 2, y=5, z=-3): ((2 & 0x3FF)<<21) | ((5 & 0x7FF)<<10) | (-3 & 0x3FF)
        let full0: u32 = ((2u32 & 0x3FF) << 21) | ((5u32 & 0x7FF) << 10) | ((-3i32 as u32) & 0x3FF);
        // v1..v3 short deltas from prev: (+1,+2,+3), (-2,+1,0), (0,-1,+2)
        let mk_short = |dx: i32, dy: i32, dz: i32| -> u16 {
            0x8000
                | (((dx as u16) & 0x1F) << 10)
                | (((dy as u16) & 0x1F) << 5)
                | ((dz as u16) & 0x1F)
        };
        let cverts = [
            (full0 >> 16) as u16,
            (full0 & 0xFFFF) as u16,
            mk_short(1, 2, 3),
            mk_short(-2, 1, 0),
            mk_short(0, -1, 2),
        ];
        buf.extend(pack_compact_idx(cverts.len() as i32));
        for w in cverts {
            buf.extend_from_slice(&w.to_le_bytes());
        }
        // 1 frame offset = 0
        buf.extend(pack_compact_idx(1));
        buf.extend_from_slice(&0u32.to_le_bytes());
        // 4 strip UVs
        buf.extend(pack_compact_idx(4));
        buf.extend_from_slice(&[0, 0, 255, 0, 0, 255, 255, 255]);

        let mut base = MeshBase {
            verts: Vec::new(),
            tris: Vec::new(),
            anim_seqs: Vec::new(),
            textures: Vec::new(),
            frame_verts: 4,
            anim_frames: 1,
            mesh_scale: [1.0; 3],
            mesh_origin: [0.0; 3],
            rot_origin: [0; 3],
            faces: Vec::new(),
            wedges: Vec::new(),
            materials: Vec::new(),
            special_verts: 3,
        };
        let mut r = PkgReader::new(&buf, &pkg);
        read_dreamcast_lod_tail(&mut r, &mut base).unwrap();

        assert_eq!(base.special_verts, 0);

        assert_eq!(base.verts.len(), 4);
        assert_eq!(base.wedges.len(), 4);
        assert_eq!(base.faces.len(), 2);
        assert_eq!(base.faces[0].i_wedge, [0, 1, 2]);
        assert_eq!(base.faces[1].i_wedge, [1, 3, 2]);
        let unpack =
            |w: u32| -> (i32, i32, i32) { (sbits(w, 11), sbits(w >> 11, 11), sbits(w >> 22, 10)) };
        assert_eq!(unpack(base.verts[0]), (4, 5, -3));
        assert_eq!(unpack(base.verts[1]), (5, 7, 0));
        assert_eq!(unpack(base.verts[2]), (3, 8, 0));
        assert_eq!(unpack(base.verts[3]), (3, 7, 2));

        // Mismatched frame_offsets count errors cleanly instead of panicking.
        let bad = [0u8, 0u8, 0u8, 0u8];
        let mut r_bad = PkgReader::new(&bad, &pkg);
        let mut base_bad = MeshBase {
            verts: Vec::new(),
            tris: Vec::new(),
            anim_seqs: Vec::new(),
            textures: Vec::new(),
            frame_verts: 4,
            anim_frames: 2,
            mesh_scale: [1.0; 3],
            mesh_origin: [0.0; 3],
            rot_origin: [0; 3],
            faces: Vec::new(),
            wedges: Vec::new(),
            materials: Vec::new(),
            special_verts: 0,
        };
        assert!(read_dreamcast_lod_tail(&mut r_bad, &mut base_bad).is_err());
    }

    #[test]
    fn reads_unreal_088_v35_mesh_body() {
        use crate::ir::material::{PF_MASKED, PF_TWO_SIDED};
        use crate::package::NameTableEntry;
        let mut pkg = dummy_ue1_v69();
        pkg.header.version = 35;
        pkg.names = ["None", "Walk", "Footstep"]
            .iter()
            .map(|n| NameTableEntry {
                name: n.to_string(),
                flags: 0,
                non_case_preserving_hash: 0,
                case_preserving_hash: 0,
            })
            .collect();
        assert!(is_early_1997_mesh(&pkg));

        let f32b = |v: f32| v.to_le_bytes();
        let mut buf = Vec::new();
        // Verts: 2 frames x 3 verts.
        buf.extend(pack_compact_idx(6));
        for w in 0u32..6 {
            buf.extend_from_slice(&(w * 8).to_le_bytes());
        }
        // Tris: 16-byte FMeshTris, MT_Masked with TextureNum 1, then a
        // type-8 weapon placeholder that the reader drops.
        buf.extend(pack_compact_idx(2));
        for v in [0u16, 1, 2] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        buf.extend_from_slice(&[3, 7, 10, 20, 30, 40, 50, 60, 1, 0]);
        for v in [0u16, 1, 2] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        buf.extend_from_slice(&[8, 8, 0, 0, 0, 0, 0, 0, 0, 0]);
        // AnimSeqs: Walk, start 0, 2 frames, notify 0 x1, 15 fps.
        buf.extend(pack_compact_idx(1));
        buf.extend(pack_compact_idx(1));
        for v in [0u16, 2, 0, 1] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        buf.extend_from_slice(&f32b(15.0));
        // Connects (3 x 8 bytes), per-frame bounds (2 x 25), vert links (1 x 4).
        buf.extend(pack_compact_idx(3));
        buf.extend_from_slice(&[0; 24]);
        buf.extend(pack_compact_idx(2));
        buf.extend_from_slice(&[0; 50]);
        buf.extend(pack_compact_idx(1));
        buf.extend_from_slice(&[0; 4]);
        // Textures: [null, export 5].
        buf.extend(pack_compact_idx(2));
        buf.extend(pack_compact_idx(0));
        buf.extend(pack_compact_idx(5));
        // Notifys: (0.5, Footstep).
        buf.extend(pack_compact_idx(1));
        buf.extend_from_slice(&f32b(0.5));
        buf.extend(pack_compact_idx(2));
        // FrameVerts, AnimFrames, AndFlags, OrFlags.
        for v in [3i32, 2, 0, 0] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for v in [0.5f32, 0.5, 1.0, 1.0, 2.0, 3.0] {
            buf.extend_from_slice(&f32b(v)); // Scale, Origin
        }
        for v in [0i32, 16384, 0, 0, 0] {
            buf.extend_from_slice(&v.to_le_bytes()); // RotOrigin, CurPoly, CurVertex
        }

        let mut r = PkgReader::new(&buf, &pkg);
        let base = read_early_1997_mesh(&mut r, &pkg).unwrap();
        assert_eq!(r.remaining(), 0);
        assert_eq!(base.verts.len(), 6);
        assert_eq!((base.frame_verts, base.anim_frames), (3, 2));
        assert_eq!(base.tris.len(), 1);
        assert_eq!(base.tris[0].i_vertex, [0, 1, 2]);
        assert_eq!(base.tris[0].uv, [[10, 20], [30, 40], [50, 60]]);
        assert_eq!(base.tris[0].texture_index, 1);
        assert_eq!(base.tris[0].poly_flags, PF_MASKED | PF_TWO_SIDED);
        assert_eq!(base.anim_seqs.len(), 1);
        assert_eq!(base.anim_seqs[0].name, "Walk");
        assert_eq!(
            (base.anim_seqs[0].start_frame, base.anim_seqs[0].num_frames),
            (0, 2)
        );
        assert_eq!(base.anim_seqs[0].rate, 15.0);
        assert_eq!(base.textures, vec![0, 5]);
        assert_eq!(base.mesh_scale, [0.5, 0.5, 1.0]);
        assert_eq!(base.rot_origin, [0, 16384, 0]);
    }

    #[test]
    fn rejects_excessive_wedge_influence_expansion() {
        let weights = vec![vec![(0, 1.0); 2048]];
        let wedges = vec![(0, [0.; 2]); 2049];
        let result = assemble_skeletal_mesh(
            "Repeated",
            IrSkeleton::new(),
            &[Default::default()],
            &wedges,
            &[],
            &weights,
            &[],
            &[],
        );
        assert!(result
            .err()
            .is_some_and(|e| e.to_string().contains("expanded influences")));
    }

    #[test]
    fn build_influences_preserves_multi_bone_weights_per_vertex() {
        let idx = vec![
            RawBoneInfIndex {
                weight_index: 0,
                number: 1,
                _detail_a: 0,
                _detail_b: 0,
            },
            RawBoneInfIndex {
                weight_index: 1,
                number: 1,
                _detail_a: 0,
                _detail_b: 0,
            },
        ];
        let weights = vec![
            RawBoneInfluence {
                point_index: 0,
                bone_weight: 32768,
            },
            RawBoneInfluence {
                point_index: 0,
                bone_weight: 32767,
            },
        ];
        let out = build_influences(&idx, &weights, 1).unwrap();
        assert_eq!(out[0].len(), 2);
        assert_eq!(out[0][0].0, 0);
        assert_eq!(out[0][1].0, 1);
        assert!((out[0][0].1 - (32768.0 / 65535.0)).abs() < 1e-4);
        assert!((out[0][1].1 - (32767.0 / 65535.0)).abs() < 1e-4);
    }

    #[test]
    fn unreal_ii_vertex_sequences_omit_the_skeletal_group_index() {
        let mut pkg = dummy_ue1_v69();
        pkg.header.version = 68;
        pkg.names = vec![crate::package::NameTableEntry {
            name: "All".into(),
            ..Default::default()
        }];
        let mut bytes = vec![1, 0, 0]; // count, name, group
        bytes.extend(0_i32.to_le_bytes());
        bytes.extend(12_i32.to_le_bytes());
        bytes.push(0); // no notifies
        bytes.extend(24_f32.to_le_bytes());
        bytes.push(0xaa);
        for licensee in [7, 15] {
            pkg.header.licensee_version = licensee;
            assert!(is_ue1_extra_ci_anim_seq(&pkg));
            let mut r = PkgReader::new(&bytes, &pkg);
            let seqs = read_anim_seqs(&mut r, &pkg, vertex_extra_group_index(&pkg)).unwrap();
            assert_eq!(seqs[0].num_frames, 12);
            assert_eq!(r.read_u8().unwrap(), 0xaa);
        }
        pkg.header.version = 69;
        assert!(vertex_extra_group_index(&pkg));
    }

    #[test]
    fn ue1_v69_anim_seqs_skips_extra_byte_and_rejects_huge_remap() {
        let mut pkg = dummy_ue1_v69();
        pkg.header.licensee_version = 127;
        pkg.names = vec![
            crate::package::NameTableEntry {
                name: "All".into(),
                ..Default::default()
            },
            crate::package::NameTableEntry {
                name: "None".into(),
                ..Default::default()
            },
        ];

        // 1 sequence: Name(0), Group(1), extra(0), StartFrame(0), NumFrames(151), Notifys(0), Rate(30.0)
        let mut buf = Vec::new();
        buf.extend(pack_compact_idx(1));
        buf.extend(pack_compact_idx(0));
        buf.extend(pack_compact_idx(1));
        buf.extend(pack_compact_idx(0)); // extra v69/63+ byte
        buf.extend_from_slice(&0i32.to_le_bytes());
        buf.extend_from_slice(&151i32.to_le_bytes());
        buf.extend(pack_compact_idx(0));
        buf.extend_from_slice(&30.0f32.to_le_bytes());
        buf.push(0xAA);
        let mut r = PkgReader::new(&buf, &pkg);
        let seqs = read_anim_seqs(&mut r, &pkg, is_ue1_extra_ci_anim_seq(&pkg)).unwrap();
        assert_eq!(seqs.len(), 1);
        assert_eq!(seqs[0].name, "All");
        assert_eq!(seqs[0].num_frames, 151);
        assert_eq!(r.read_u8().unwrap(), 0xAA);

        // Build a synthetic ULodMesh with huge frame_verts/anim_frames inside RemapAnimVerts
        // and confirm read_mesh_base returns Err(InvalidData) instead of panicking on OOM.
        let mut mb = Vec::new();
        mb.extend(pack_compact_idx(1)); // None property (index 1 -> "None")
        mb.extend_from_slice(&[0u8; 25]); // FBox
        mb.extend_from_slice(&[0u8; 16]); // FSphere (v > 61)
        mb.extend_from_slice(&0i32.to_le_bytes()); // verts skip_offset
        mb.extend(pack_compact_idx(1)); // 1 vert
        mb.extend_from_slice(&0u32.to_le_bytes());
        mb.extend_from_slice(&0i32.to_le_bytes()); // tris skip_offset
        mb.extend(pack_compact_idx(0)); // 0 tris
        mb.extend(pack_compact_idx(0)); // 0 anim_seqs
        mb.extend_from_slice(&0i32.to_le_bytes()); // connects skip
        mb.extend(pack_compact_idx(0));
        mb.extend_from_slice(&[0u8; 25 + 16]); // FBox + FSphere
        mb.extend_from_slice(&0i32.to_le_bytes()); // vert_links skip
        mb.extend(pack_compact_idx(0));
        mb.extend(pack_compact_idx(0)); // textures
        mb.extend(pack_compact_idx(0)); // boxes
        mb.extend(pack_compact_idx(0)); // spheres
        mb.extend_from_slice(&100_000i32.to_le_bytes()); // frame_verts (huge)
        mb.extend_from_slice(&100_000i32.to_le_bytes()); // anim_frames (huge)
        mb.extend_from_slice(&0u32.to_le_bytes()); // and_flags
        mb.extend_from_slice(&0u32.to_le_bytes()); // or_flags
        mb.extend_from_slice(&[0u8; 12 + 12 + 12 + 8]); // scale, origin, rot, cur_poly, cur_vert
        mb.extend(pack_compact_idx(0)); // lod_count (v >= 66)
        for _ in 0..5 {
            mb.extend(pack_compact_idx(0)); // collapse_point, face_level, faces, collapse_wedge, wedges
        }
        mb.extend(pack_compact_idx(0)); // materials
        mb.extend(pack_compact_idx(0)); // special_faces
        mb.extend_from_slice(&[0u8; 8 + 24]); // model_verts, special_verts, 6 f32s
        mb.extend(pack_compact_idx(1)); // remap_anim_verts = [0]
        mb.extend_from_slice(&0u16.to_le_bytes());
        mb.extend_from_slice(&1i32.to_le_bytes()); // old_frame_verts
        let mut mr = PkgReader::new(&mb, &pkg);
        let Err(err) = read_mesh_base(&mut mr, &pkg, true) else {
            panic!("expected implausible RemapAnimVerts error");
        };
        assert!(
            err.to_string()
                .contains("implausible RemapAnimVerts dimensions"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn parses_early_ue2_skeletal_meshes_v83_and_v94() {
        let write_vec3 = |buf: &mut Vec<u8>, v: [f32; 3]| {
            for f in v {
                buf.extend_from_slice(&f.to_le_bytes());
            }
        };
        let build_pkg = |ver: i32, lic: i32| {
            let mut p = dummy_ue1_v69();
            p.header.version = ver;
            p.header.licensee_version = lic;
            p.names = ["None", "Root"]
                .into_iter()
                .map(|s| crate::package::NameTableEntry {
                    name: s.into(),
                    ..Default::default()
                })
                .collect();
            p
        };

        let build_mesh_bytes = |ver: i32, last_wedge: u16| {
            let mut buf = Vec::new();
            buf.push(0); // None prop
            buf.extend_from_slice(&[0u8; 25 + 16]); // FBox + FSphere (v > 61 = 16B)
            buf.extend_from_slice(&3i32.to_le_bytes()); // VertexCount
            buf.push(0); // Verts
            buf.push(0); // FMeshTri2
            buf.extend(pack_compact_idx(1)); // Textures len = 1
            buf.extend(pack_compact_idx(-1));
            write_vec3(&mut buf, [0.5, 0.5, 0.5]); // Scale
            write_vec3(&mut buf, [0.0, 0.0, 7.0]); // Origin
            for angle in [0i32, -16384, 0] {
                buf.extend_from_slice(&angle.to_le_bytes()); // RotOrigin
            }
            buf.push(0); // CollapsePointThus
            buf.push(0); // FaceLevel
            buf.extend(pack_compact_idx(1)); // 1 Face
            for w in [0u16, 1, last_wedge, 0] {
                buf.extend_from_slice(&w.to_le_bytes());
            }
            buf.push(0); // CollapseWedgeThus
            buf.extend(pack_compact_idx(3)); // 3 Wedges
            let uv = if ver == 83 { 255.0f32 } else { 1.0f32 };
            for i in 0u16..3 {
                buf.extend_from_slice(&i.to_le_bytes());
                buf.extend_from_slice(&uv.to_le_bytes());
                buf.extend_from_slice(&0.0f32.to_le_bytes());
            }
            buf.extend(pack_compact_idx(1)); // 1 Material
            buf.extend_from_slice(&0u32.to_le_bytes());
            buf.extend_from_slice(&0i32.to_le_bytes());
            if ver >= 88 {
                buf.extend_from_slice(&0u32.to_le_bytes());
            }
            buf.extend_from_slice(&[0u8; 24]); // MeshScaleMax..LODZDisplace
            if ver >= 88 {
                buf.push(0); // SpecialFaces
                buf.push(0); // SpecialVerts
            }
            buf.extend(pack_compact_idx(3)); // Points2
            write_vec3(&mut buf, [1.0, 2.0, 3.0]);
            write_vec3(&mut buf, [4.0, 5.0, 6.0]);
            write_vec3(&mut buf, [7.0, 8.0, 9.0]);
            buf.extend(pack_compact_idx(1)); // RefSkeleton (1 bone)
            buf.extend(pack_compact_idx(1)); // "Root"
            buf.extend_from_slice(&0u32.to_le_bytes()); // Flags
            buf.extend_from_slice(&[0u8; 16 + 12 + 16 + 8]); // Quat + Pos + Len/Size + Children/Parent
            if ver == 83 {
                buf.extend(pack_compact_idx(1)); // BoneWeightIndices
                buf.extend_from_slice(&0u16.to_le_bytes());
                buf.extend_from_slice(&3u16.to_le_bytes());
                buf.extend_from_slice(&0u32.to_le_bytes());
                buf.extend(pack_compact_idx(3)); // BoneWeights
                for pt in 0u16..3 {
                    buf.extend_from_slice(&pt.to_le_bytes());
                    buf.extend_from_slice(&u16::MAX.to_le_bytes());
                }
                buf.extend(pack_compact_idx(5)); // animation ref
            } else {
                buf.extend(pack_compact_idx(5)); // animation ref
                buf.extend_from_slice(&1i32.to_le_bytes()); // SkeletalDepth
                buf.extend(pack_compact_idx(1)); // WeightIndices (1 bucket)
                buf.extend(pack_compact_idx(3)); // 3 points
                for pt in 0u16..3 {
                    buf.extend_from_slice(&pt.to_le_bytes());
                }
                buf.extend_from_slice(&0i32.to_le_bytes()); // start_bone_inf
                buf.extend(pack_compact_idx(3)); // BoneInfluences
                for _ in 0..3 {
                    buf.extend_from_slice(&u16::MAX.to_le_bytes());
                    buf.extend_from_slice(&0u16.to_le_bytes());
                }
            }
            buf
        };

        for (ver, lic) in [(83, 763), (94, 14)] {
            let pkg = build_pkg(ver, lic);
            let bytes = build_mesh_bytes(ver, 2);
            let exp = ExportEntry {
                class: crate::package::ObjectRef::Null,
                super_field: crate::package::ObjectRef::Null,
                archetype: crate::package::ObjectRef::Null,
                outer: crate::package::ObjectRef::Null,
                object_name: format!("Skel_{ver}"),
                flags: 0,
                serial_size: bytes.len() as i64,
                serial_offset: 0,
            };
            let (mesh, anim_ref) = parse_skeletal_mesh(&pkg, &exp, &bytes, true).unwrap();
            assert_eq!(anim_ref, 5);
            assert_eq!(mesh.vertices.len(), 3);
            assert_eq!(mesh.vertices[0].position, [1.0, -2.0, 3.0]);
            assert_eq!(
                mesh.legacy_placement,
                Some(LegacyMeshPlacement {
                    origin: [0.0, 0.0, 7.0],
                    rotation: [0, -16384, 0],
                    scale: [0.5; 3],
                })
            );
            assert!((mesh.vertices[0].uv[0] - 1.0).abs() < 1e-6);
            assert_eq!(mesh.vertices[0].influences[0].bone, 0);
            assert!((mesh.vertices[0].influences[0].weight - 1.0).abs() < 1e-5);
            assert_eq!(mesh.indices, vec![1, 0, 2]);
            let selected = super::super::read_skeletal_mesh_export(&pkg, &exp, &bytes).unwrap();
            assert_eq!(selected, mesh);
            assert!(matches!(
                parse_skeletal_mesh(&pkg, &exp, &build_mesh_bytes(ver, 3), true),
                Err(ParseError::IndexOutOfRange {
                    index: 3,
                    len: 3,
                    ..
                })
            ));
        }
    }
}
