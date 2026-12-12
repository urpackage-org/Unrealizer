// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `Mesh` and `Texture` objects of the 1997 alpha "Unrealfile" container
//! (`package::unrealfile`). A mesh is a small header object pointing at one
//! database object per array (`MeshVerts`, `MeshTris`, `MeshAnimSeqs`, an
//! `Array` of 16 texture slots, ...); the records are the ones Unreal 0.88
//! (`v35`) later inlined into the mesh export, so the result is the same
//! [`MeshBase`] the package reader builds.
//!
//! Field order: 0.86 source `UnMesh.h` `UMesh::SerializeHeader` and `UnObj.h`
//! `UTexture::SerializeHeader`. The headers grew between builds without a
//! reliable file-version bump (0.874d ships a `v25` `SBase.utx` with the
//! `v27`/`v30` headers), so the layout is picked by header size and the
//! fields are read from the end of the header, where they never moved.

use crate::assets::common::PkgReader;
use crate::codecs::texture::{decode_texture_data, TEXF_P8};
use crate::error::{ParseError, Result};
use crate::ir::{IrTexture, IrTextureMip};
use crate::package::unrealfile::{Unrealfile, UnrealfileObject};
use crate::package::{ExportEntry, Package};

use super::mesh::{read_early_1997_tri, MeshBase, RawAnimSeq};

/// `UTexture::Mips[MAX_MIPS]`.
const MAX_MIPS: usize = 12;

fn unsupported(object: &UnrealfileObject) -> ParseError {
    ParseError::Unsupported(format!(
        "Unrealfile {} {}: unknown {}-byte header layout",
        object.class, object.name, object.header_size
    ))
}

/// The data bytes of the object `reference` points at, which must be of
/// class `class` (`None` for a null reference).
fn database<'a>(
    file: &Unrealfile,
    data: &'a [u8],
    reference: u32,
    class: &str,
) -> Result<Option<&'a [u8]>> {
    let Some(object) = file.object(reference)? else {
        return Ok(None);
    };
    if object.class != class {
        return Err(ParseError::InvalidData {
            offset: object.header_offset as u64,
            message: format!("expected a {class}, found {} {}", object.class, object.name),
        });
    }
    object.data(data).map(Some)
}

/// Read a `Mesh` object and the databases it references.
pub(super) fn read_mesh_base(pkg: &Package, export: &ExportEntry, data: &[u8]) -> Result<MeshBase> {
    let file = Unrealfile::parse(data)?;
    let object = file.export_object(export)?;
    let header = object.header(data)?;
    // From `Verts` to the end: 8 object refs, FrameVerts, AnimFrames,
    // AndFlags, OrFlags, Scale, Origin, RotOrigin, CurPoly, CurVertex.
    // `FRotation` is 3 x u16 in 0.864v - 0.866q and 3 x i32 from the July
    // 1997 0.86 source on (149-byte header, `FIN1.unr`).
    let (tail, wide_rotation) = match header.len() {
        143 => (86, false),
        149 | 151 | 169 => (92, true),
        _ => return Err(unsupported(object)),
    };
    let mut r = PkgReader::new(&header[header.len() - tail..], pkg);
    let mut refs = [0u32; 8];
    for reference in &mut refs {
        *reference = r.read_u32()?;
    }
    let [verts_ref, tris_ref, seqs_ref, _connects, _bounds, _vert_links, textures_ref, _notifys] =
        refs;
    let frame_verts = r.read_i32()?;
    let anim_frames = r.read_i32()?;
    let _and_flags = r.read_u32()?;
    let _or_flags = r.read_u32()?;
    let s = r.read_fvector()?;
    let o = r.read_fvector()?;
    let mut rot_origin = [0i32; 3];
    for axis in &mut rot_origin {
        *axis = if wide_rotation {
            r.read_i32()?
        } else {
            i32::from(r.read_u16()?)
        };
    }

    let u32s = |bytes: &[u8]| -> Vec<u32> {
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect()
    };
    let verts = u32s(database(&file, data, verts_ref, "MeshVerts")?.unwrap_or_default());

    let tri_bytes = database(&file, data, tris_ref, "MeshTris")?.unwrap_or_default();
    let mut r = PkgReader::new(tri_bytes, pkg);
    let mut tris = Vec::with_capacity(tri_bytes.len() / 16);
    for _ in 0..tri_bytes.len() / 16 {
        tris.extend(read_early_1997_tri(&mut r)?);
    }

    // FMeshAnimSeq: u16 Name, u16 StartFrame, u16 NumFrames, u16 StartNotify,
    // u16 NumNotifys, f32 Rate.
    let seq_bytes = database(&file, data, seqs_ref, "MeshAnimSeqs")?.unwrap_or_default();
    let mut r = PkgReader::new(seq_bytes, pkg);
    let mut anim_seqs = Vec::with_capacity(seq_bytes.len() / 14);
    for _ in 0..seq_bytes.len() / 14 {
        let name = file.name(r.read_u16()?)?.to_owned();
        let start_frame = i32::from(r.read_u16()?);
        let num_frames = i32::from(r.read_u16()?);
        r.skip(4)?;
        anim_seqs.push(RawAnimSeq {
            name,
            start_frame,
            num_frames,
            rate: r.read_f32()?,
        });
    }

    let textures = u32s(database(&file, data, textures_ref, "Array")?.unwrap_or_default())
        .into_iter()
        .map(|reference| file.package_ref(reference).to_raw())
        .collect();

    Ok(MeshBase {
        verts,
        tris,
        anim_seqs,
        textures,
        frame_verts,
        anim_frames,
        mesh_scale: [s.x, s.y, s.z],
        mesh_origin: [o.x, o.y, o.z],
        rot_origin,
        faces: Vec::new(),
        wedges: Vec::new(),
        materials: Vec::new(),
        special_verts: 0,
    })
}

/// Read a `Texture` object: 8-bit indices into its `Palette` object, with
/// every mip in one data block at the offsets the header lists.
pub(crate) fn read_texture(export: &ExportEntry, data: &[u8]) -> Result<IrTexture> {
    let file = Unrealfile::parse(data)?;
    let object = file.export_object(export)?;
    let header = object.header(data)?;
    // The palette reference follows `Num, Max` (0.864v - 0.866q) or the four
    // sub-texture references added after them (July 1997 0.86 source on).
    let palette_at = match header.len() {
        138 => 24,
        154 => 40,
        164 => 42,
        183 => 48,
        _ => return Err(unsupported(object)),
    };
    // From `UBits` to the end: u8 UBits, u8 VBits, i32 USize, i32 VSize,
    // i32 ColorBytes, u32 CameraCaps, 3 x FColor, u32 MipOffset[12].
    let u32_at = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
    let end = header.len();
    let (width, height) = (u32_at(end - 76), u32_at(end - 72));
    if !(1..=4096).contains(&width) || !(1..=4096).contains(&height) {
        return Err(ParseError::InvalidData {
            offset: object.header_offset as u64,
            message: format!("{}: implausible texture size {width}x{height}", object.name),
        });
    }

    // FColor: R, G, B, RemapIndex. The engine never reads a palette alpha.
    let colors = database(&file, data, u32_at(palette_at), "Palette")?.ok_or_else(|| {
        ParseError::InvalidData {
            offset: object.header_offset as u64,
            message: format!("{}: texture has no palette", object.name),
        }
    })?;
    let mut palette: Vec<[u8; 4]> = colors
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| [c[0], c[1], c[2], 255])
        .collect();
    palette.resize(256, [0, 0, 0, 255]);

    // Mips are stored largest-first in 0.871d and smallest-first before and
    // after it; the offset table covers both.
    let pixels = object.data(data)?;
    let mut texture = IrTexture::new(export.object_name.clone());
    for level in 0..MAX_MIPS {
        let (w, h) = ((width >> level).max(1), (height >> level).max(1));
        let offset = u32_at(end - 4 * MAX_MIPS + 4 * level) as usize;
        let Some(indices) = pixels.get(offset..offset + (w * h) as usize) else {
            break;
        };
        texture.push_mip(IrTextureMip {
            width: w,
            height: h,
            pixels: decode_texture_data(TEXF_P8, indices, w as usize, h as usize, Some(&palette))?,
        })?;
        if w == 1 && h == 1 {
            break;
        }
    }
    if texture.mips.is_empty() {
        return Err(ParseError::InvalidData {
            offset: object.data_offset as u64,
            message: format!("{}: texture has no mip levels", object.name),
        });
    }
    Ok(texture)
}
