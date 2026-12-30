// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE1 vertex mesh (`.3d`) deserialization.
//!
//! UT99 (and Unreal 1 generally) stores non-skeletal character meshes as a pair
//! of files: `*_d.3d` holds the triangle topology (vertex indices, byte UVs,
//! per-poly surface flags and texture slot) and `*_a.3d` holds the animation:
//! one packed vertex position per base vertex, per frame. There are no bones;
//! animation is pure vertex morphing, so the reader emits a rigid mesh bound to
//! a single root bone plus one `IrMorphTarget` per animation frame.
//!
//! Layout (cross-checked against the community `UE1-VertexMesh-Blender-IO`
//! importer/exporter, which round-trips real UT99 assets):
//!
//! `*_d.3d`:
//! ```text
//! 48-byte header:
//!   u16 poly_count            (offset 0)
//!   u16 vertex_count          (offset 2)
//!   44 bytes of legacy/unused fields
//! poly_count * 16-byte polygons:
//!   u16 vertex_index[3]       (offsets  0..6)
//!   u8  type                 (offset   6, see `poly_flags_for_type`)
//!   u8  _unused              (offset   7)
//!   u8  uv[3][2]             (offsets  8..14, byte U/V per corner)
//!   u8  texture_index        (offset  14)
//!   u8  _unused              (offset  15)
//! ```
//!
//! `*_a.3d`:
//! ```text
//! 4-byte header:
//!   u16 frame_count           (offset 0)
//!   u16 frame_size            (offset 2)
//! frame_count * frame_size bytes; frame_size / vertex_count is 4 (Unreal
//! packed) or 8 (Ion Storm int16). Unreal format packs each vertex as a 32-bit
//! word: X = bits 0..11 (11 bits), Y = bits 11..22 (11 bits), Z = bits 22..32
//! (10 bits), signed and scaled by /8, /8, /4.
//! ```

use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};
use crate::ir::material::{
    PF_ENVIRONMENT, PF_MASKED, PF_MODULATED, PF_NO_SMOOTH, PF_TRANSLUCENT, PF_TWO_SIDED, PF_UNLIT,
};
use crate::ir::{
    IrBone, IrInfluence, IrMeshMaterial, IrMeshSection, IrMorphTarget, IrSkeletalMesh, IrSkeleton,
    IrVertex,
};

const DATA_HEADER_SIZE: usize = 48;
const ANIM_HEADER_SIZE: usize = 4;

/// One `.3d` polygon: three base-vertex indices plus per-corner byte UVs.
struct RawPolygon {
    vertex_index: [u16; 3],
    poly_flags: u32,
    uv: [[u8; 2]; 3],
    texture_index: u8,
}

/// The `PolyFlags` a triangle's type byte stands for, as the engine's mesh
/// import maps it: the low four bits are the kind (1 two-sided, 2 translucent,
/// 3 masked, 4 modulated), `0x10` is unlit, `0x40` is environment-mapped, and
/// `0x80` disables bilinear magnification smoothing (`PF_NoSmooth`). `None`
/// for type 8, the invisible triangle that only marks where a weapon attaches.
fn poly_flags_for_type(tri_type: u8) -> Option<u32> {
    let kind = match tri_type & 0x0F {
        1 => PF_TWO_SIDED,
        2 => PF_TRANSLUCENT | PF_TWO_SIDED,
        3 => PF_MASKED | PF_TWO_SIDED,
        4 => PF_MODULATED | PF_TWO_SIDED,
        8 => return None,
        _ => 0,
    };
    let unlit = if tri_type & 0x10 != 0 { PF_UNLIT } else { 0 };
    let env = if tri_type & 0x40 != 0 {
        PF_ENVIRONMENT
    } else {
        0
    };
    let no_smooth = if tri_type & 0x80 != 0 {
        PF_NO_SMOOTH
    } else {
        0
    };
    Some(kind | unlit | env | no_smooth)
}

/// Sign-extend the low `bits` bits of `v` to a signed integer.
fn sign_extend(v: u32, bits: u32) -> i32 {
    let sign_bit = 1u32 << (bits - 1);
    let mask = (1u32 << bits) - 1;
    let v = v & mask;
    if v & sign_bit != 0 {
        v as i32 - (1i32 << bits)
    } else {
        v as i32
    }
}

/// Decode one Unreal-packed (32-bit) vertex position. The word holds X/Y/Z as
/// 11/11/10-bit signed integers scaled by /8, /8, /4.
fn decode_packed_vertex(word: u32) -> [f32; 3] {
    [
        sign_extend(word, 11) as f32 / 8.0,
        sign_extend(word >> 11, 11) as f32 / 8.0,
        sign_extend(word >> 22, 10) as f32 / 4.0,
    ]
}

/// Read a complete UE1 vertex mesh from its `*_d.3d` and `*_a.3d` byte streams.
/// `anim` may be the whole animation file; if animation data is absent the mesh
/// is still produced with no morph targets.
pub fn read_vertex_mesh(data: &[u8], anim: &[u8]) -> Result<IrSkeletalMesh> {
    let mut r = BinaryReader::new(data);

    let poly_count = r.read_u16()? as usize;
    let vertex_count = r.read_u16()? as usize;
    // Skip the 44 bytes of legacy/unused header fields.
    r.skip(DATA_HEADER_SIZE - 4)?;

    let mut polys = Vec::with_capacity(poly_count.min(1_000_000));
    let mut weapon_tri: Option<[u16; 3]> = None;
    for _ in 0..poly_count {
        let mut vertex_index = [0u16; 3];
        for v in &mut vertex_index {
            *v = r.read_u16()?;
        }
        let tri_type = r.read_u8()?;
        let _unused_color = r.read_u8()?;
        let mut uv = [[0u8; 2]; 3];
        for corner in &mut uv {
            corner[0] = r.read_u8()?;
            corner[1] = r.read_u8()?;
        }
        let texture_index = r.read_u8()?;
        let _unused = r.read_u8()?;
        let Some(poly_flags) = poly_flags_for_type(tri_type) else {
            if weapon_tri.is_none() && vertex_index.iter().all(|&v| (v as usize) < vertex_count) {
                weapon_tri = Some(vertex_index);
            }
            continue;
        };
        polys.push(RawPolygon {
            vertex_index,
            poly_flags,
            uv,
            texture_index,
        });
    }

    if polys.is_empty() {
        return Err(ParseError::InvalidData {
            offset: DATA_HEADER_SIZE as u64,
            message: "UE1 vertex mesh has no drawable polygons".into(),
        });
    }
    let frames = read_frames(anim, vertex_count)?;

    Ok(build_mesh(polys, frames, weapon_tri))
}

/// Read every animation frame's base-vertex positions. Returns an empty vector
/// when no animation bytes are supplied.
fn read_frames(anim: &[u8], vertex_count: usize) -> Result<Vec<Vec<[f32; 3]>>> {
    if anim.is_empty() {
        return Ok(Vec::new());
    }
    let mut r = BinaryReader::new(anim);
    let frame_count = r.read_u16()? as usize;
    let frame_size = r.read_u16()? as usize;

    if vertex_count == 0 {
        return Ok(Vec::new());
    }
    // Frame size is at least `vertex_count * stride` (4 = Unreal packed,
    // 8 = Ion Storm int16); early packages pad frames up to a power-of-2
    // boundary (e.g. 254 * 4 = 1016 padded to 1024).
    // Some pre-v35 Unrealfile-container files (queen, pupae, heart) write `vertex_count * 3`
    // as the frame size but still store 4 bytes per vertex: trust the payload.
    let (stride, frame_pad) = if frame_size == vertex_count * 3
        && r.remaining() == frame_count * vertex_count * 4
    {
        (4usize, 0usize)
    } else if frame_size == vertex_count * 8 {
        (8usize, 0usize)
    } else if frame_size >= vertex_count * 4
        && frame_size < vertex_count * 8
        && (frame_size - vertex_count * 4) <= 64
    {
        (4usize, frame_size - vertex_count * 4)
    } else {
        return Err(ParseError::InvalidData {
            offset: ANIM_HEADER_SIZE as u64,
            message: format!(
                "unrecognized UE1 vertex-mesh animation frame size {frame_size} for {vertex_count} vertices"
            ),
        });
    };

    let mut frames = Vec::with_capacity(
        frame_count
            .min(r.remaining() / frame_size.max(1))
            .min(1_000_000),
    );
    for _ in 0..frame_count {
        let mut positions = Vec::with_capacity(vertex_count.min(r.remaining() / stride));
        for _ in 0..vertex_count {
            let position = if stride == 4 {
                decode_packed_vertex(r.read_u32()?)
            } else {
                let x = r.read_i16()? as f32 / 256.0;
                let y = r.read_i16()? as f32 / 256.0;
                let z = r.read_i16()? as f32 / 256.0;
                let _pad = r.read_i16()?;
                [x, y, z]
            };
            positions.push(position);
        }
        if frame_pad > 0 {
            r.skip(frame_pad)?;
        }
        frames.push(positions);
    }
    Ok(frames)
}

/// Build the canonical mesh: one render vertex per polygon corner (wedge), a
/// single rigid root bone, and one morph target per extra animation frame.
fn build_mesh(
    polys: Vec<RawPolygon>,
    frames: Vec<Vec<[f32; 3]>>,
    weapon_tri: Option<[u16; 3]>,
) -> IrSkeletalMesh {
    let base_positions = frames.first().cloned().unwrap_or_default();

    // Material slots: one per texture index and set of flags, ordered by first
    // use, so a see-through part does not change the solid ones on its skin.
    let mut materials: Vec<IrMeshMaterial> = Vec::new();
    let mut slot_corners: Vec<Vec<u32>> = Vec::new();

    let mut vertices: Vec<IrVertex> = Vec::new();
    let mut vertex_base: Vec<usize> = Vec::new(); // base vertex index per render vertex

    for poly in &polys {
        let tex = poly.texture_index as i32;
        let slot = materials
            .iter()
            .position(|m| m.skin_index == tex && m.poly_flags == poly.poly_flags)
            .unwrap_or_else(|| {
                materials.push(IrMeshMaterial {
                    poly_flags: poly.poly_flags,
                    texture_ref: tex,
                    skin_index: tex,
                });
                slot_corners.push(Vec::new());
                materials.len() - 1
            });

        for corner in 0..3 {
            let base = poly.vertex_index[corner] as usize;
            let pos = base_positions.get(base).copied().unwrap_or([0.0; 3]);
            let uv = [
                poly.uv[corner][0] as f32 / 255.0,
                poly.uv[corner][1] as f32 / 255.0,
            ];
            let mut vertex = IrVertex::new(pos, uv);
            // Rigid mesh: every vertex is bound to the single root bone.
            vertex.influences.push(IrInfluence {
                bone: 0,
                weight: 1.0,
            });
            let idx = vertices.len() as u32;
            vertices.push(vertex);
            vertex_base.push(base);
            slot_corners[slot].push(idx);
        }
    }

    // Reorder indices so each material's run is contiguous (the glTF exporter
    // addresses sections as `[first_index, first_index + index_count)`).
    let mut indices = Vec::with_capacity(vertices.len());
    let mut sections = Vec::new();
    for (slot, run) in slot_corners.into_iter().enumerate() {
        sections.push(IrMeshSection {
            material_index: slot as i32,
            first_index: indices.len() as u32,
            index_count: run.len() as u32,
        });
        indices.extend(run);
    }

    let mut mesh = IrSkeletalMesh::new("VertexMesh");
    mesh.meters_per_uu = crate::ir::METERS_PER_UU_UE1_UE2;
    let mut skeleton = IrSkeleton::new();
    skeleton.add_bone(IrBone::new("root", -1));
    mesh.skeleton = skeleton;
    mesh.vertices = vertices;
    mesh.indices = indices;
    mesh.sections = sections;
    mesh.materials = materials;

    if let Some([v0, v1, v2]) = weapon_tri {
        let (i0, i1, i2) = (v0 as usize, v1 as usize, v2 as usize);
        if !frames.is_empty()
            && frames
                .iter()
                .all(|f| i0 < f.len() && i1 < f.len() && i2 < f.len())
        {
            mesh.weapon_triangle_frames.reserve(frames.len());
            for frame in &frames {
                mesh.weapon_triangle_frames
                    .push([frame[i0], frame[i1], frame[i2]]);
            }
        }
    }

    // Morph targets: every frame after the first becomes a delta target.
    for (i, frame) in frames.iter().enumerate().skip(1) {
        let mut target = IrMorphTarget::new(format!("frame_{i}"));
        for &base in &vertex_base {
            let delta = match (frame.get(base), base_positions.get(base)) {
                (Some(f), Some(b)) => [f[0] - b[0], f[1] - b[1], f[2] - b[2]],
                _ => [0.0; 3],
            };
            target.position_deltas.push(delta);
        }
        mesh.morph_targets.push(target);
    }

    mesh
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_only_hidden_weapon_triangles() {
        let mut data = vec![0; DATA_HEADER_SIZE];
        data[0] = 1;
        data[2] = 3;
        data.extend([0, 0, 1, 0, 2, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let err = read_vertex_mesh(&data, &[]).unwrap_err();
        assert!(err.to_string().contains("no drawable polygons"));
    }

    #[test]
    fn triangle_types_become_poly_flags() {
        // Five triangles on texture 2: plain, translucent and unlit, masked,
        // the weapon placeholder, plain again.
        let mut data = vec![0u8; DATA_HEADER_SIZE];
        data[0] = 5;
        data[2] = 3;
        for tri_type in [0u8, 0x12, 3, 8, 0] {
            data.extend_from_slice(&[0, 0, 1, 0, 2, 0, tri_type, 0, 0, 0, 0, 0, 0, 0, 2, 0]);
        }
        let mesh = read_vertex_mesh(&data, &[]).unwrap();
        let flags: Vec<u32> = mesh.materials.iter().map(|m| m.poly_flags).collect();
        assert_eq!(
            flags,
            [
                0,
                PF_TRANSLUCENT | PF_TWO_SIDED | PF_UNLIT,
                PF_MASKED | PF_TWO_SIDED
            ]
        );
        assert!(mesh.materials.iter().all(|m| m.skin_index == 2));
        let counts: Vec<u32> = mesh.sections.iter().map(|s| s.index_count).collect();
        assert_eq!(counts, [6, 3, 3]);
    }

    #[test]
    fn reads_alpha_file_whose_frame_size_says_three_bytes_per_vertex() {
        // pre-v35 `queen_a.3d`: header frame size 438 * 3, payload 438 * 4.
        let mut data = Vec::new();
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&3u16.to_le_bytes());
        data.extend_from_slice(&[0u8; DATA_HEADER_SIZE - 4]);
        data.extend_from_slice(&[0, 0, 1, 0, 2, 0]);
        data.extend_from_slice(&[0u8; 10]);
        let mut anim = Vec::new();
        anim.extend_from_slice(&1u16.to_le_bytes());
        anim.extend_from_slice(&9u16.to_le_bytes());
        anim.extend_from_slice(&[0u8; 8]);
        anim.extend_from_slice(&0x0000_0008u32.to_le_bytes()); // third vertex, X = 1
        let mesh = read_vertex_mesh(&data, &anim).unwrap();
        assert_eq!(mesh.vertices[2].position[0], 1.0);
    }

    #[test]
    fn reads_padded_frame_size_like_early_krall() {
        // 1 poly, 3 verts; frame_size = 16 (3 * 4 = 12 bytes data + 4 bytes alignment pad,
        // avoiding 3 * 8 = 24 bytes so the 4-byte padded path runs rather than Deus Ex 8-byte).
        let mut data = Vec::new();
        data.extend_from_slice(&1u16.to_le_bytes()); // poly_count
        data.extend_from_slice(&3u16.to_le_bytes()); // vertex_count
        data.extend_from_slice(&[0u8; DATA_HEADER_SIZE - 4]);
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&2u16.to_le_bytes());
        data.extend_from_slice(&[0u8; 10]); // flags + uvs + tex

        let mut anim = Vec::new();
        anim.extend_from_slice(&2u16.to_le_bytes()); // 2 frames
        anim.extend_from_slice(&16u16.to_le_bytes()); // padded frame_size
        anim.extend_from_slice(&0x0000_0008u32.to_le_bytes()); // non-zero packed frame 0 vert 0
        anim.extend_from_slice(&[0u8; 28]);

        let mesh = read_vertex_mesh(&data, &anim).unwrap();
        assert_eq!(mesh.vertices.len(), 3);
        assert_ne!(mesh.vertices[0].position[0], 0.0);
        assert_eq!(mesh.morph_targets.len(), 1);
    }

    #[test]
    fn triangle_high_bits_map_environment_and_no_smooth() {
        // Type 82 (2 + 16 + 64 = 0x52) = translucent two-sided + unlit + env-mapped;
        // Type 0x81 (1 + 128) = two-sided + no-smooth.
        let mut data = vec![0u8; DATA_HEADER_SIZE];
        data[0] = 2;
        data[2] = 3;
        for tri_type in [82u8, 0x81u8] {
            data.extend_from_slice(&[0, 0, 1, 0, 2, 0, tri_type, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        }
        let mesh = read_vertex_mesh(&data, &[]).unwrap();
        let flags: Vec<u32> = mesh.materials.iter().map(|m| m.poly_flags).collect();
        assert_eq!(
            flags,
            [
                PF_TRANSLUCENT | PF_TWO_SIDED | PF_UNLIT | PF_ENVIRONMENT,
                PF_TWO_SIDED | PF_NO_SMOOTH,
            ]
        );
    }

    #[test]
    fn extracts_weapon_triangle_frames_and_guards_out_of_bounds() {
        let pack = |x: i32, y: i32, z: i32| -> [u8; 4] {
            let w = ((x * 8) as u32 & 0x7FF)
                | (((y * 8) as u32 & 0x7FF) << 11)
                | (((z * 4) as u32 & 0x3FF) << 22);
            w.to_le_bytes()
        };

        // 2 polys (1 drawable + 1 weapon placeholder), 6 verts, 2 frames.
        let mut data = vec![0u8; DATA_HEADER_SIZE];
        data[0] = 2;
        data[2] = 6;
        // Drawable tri: verts 0, 1, 2
        data.extend_from_slice(&[0, 0, 1, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // Weapon tri (type 8): verts 3, 4, 5
        data.extend_from_slice(&[3, 0, 4, 0, 5, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0]);

        let mut anim = Vec::new();
        anim.extend_from_slice(&2u16.to_le_bytes()); // 2 frames
        anim.extend_from_slice(&24u16.to_le_bytes()); // 6 * 4 bytes
                                                      // Frame 0: verts 0..3 at origin, weapon verts 3..6 at (1,0,0), (2,0,0), (1,0,1)
        for v in [
            [0, 0, 0],
            [0, 0, 0],
            [0, 0, 0],
            [1, 0, 0],
            [2, 0, 0],
            [1, 0, 1],
        ] {
            anim.extend_from_slice(&pack(v[0], v[1], v[2]));
        }
        // Frame 1: weapon verts shifted +10 on X
        for v in [
            [0, 0, 0],
            [0, 0, 0],
            [0, 0, 0],
            [11, 0, 0],
            [12, 0, 0],
            [11, 0, 1],
        ] {
            anim.extend_from_slice(&pack(v[0], v[1], v[2]));
        }

        let mesh = read_vertex_mesh(&data, &anim).unwrap();
        assert_eq!(mesh.weapon_triangle_frames.len(), 2);
        assert_eq!(
            mesh.weapon_triangle_frames[0],
            [[1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [1.0, 0.0, 1.0]]
        );
        assert_eq!(
            mesh.weapon_triangle_frames[1],
            [[11.0, 0.0, 0.0], [12.0, 0.0, 0.0], [11.0, 0.0, 1.0]]
        );

        // Out-of-bounds weapon vertex index must not panic and leaves weapon_triangle_frames empty.
        data[DATA_HEADER_SIZE + 16] = 99;
        let mesh_oob = read_vertex_mesh(&data, &anim).unwrap();
        assert!(mesh_oob.weapon_triangle_frames.is_empty());

        // If an earlier type-8 triangle is out-of-bounds, a later valid type-8 triangle is still used.
        data[0] = 3;
        data.extend_from_slice(&[3, 0, 4, 0, 5, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let mesh_second = read_vertex_mesh(&data, &anim).unwrap();
        assert_eq!(mesh_second.weapon_triangle_frames.len(), 2);
        assert_eq!(
            mesh_second.weapon_triangle_frames[0],
            [[1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [1.0, 0.0, 1.0]]
        );
    }
}
