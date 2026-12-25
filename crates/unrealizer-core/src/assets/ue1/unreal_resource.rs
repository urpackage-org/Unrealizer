// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! The 1995 "Unreal Resource" container (`.UNR` of the Sept-Dec 1995 tech
//! demos and editor betas), which predates the "Unrealfile" and the package.
//!
//! Layout, read back to front (every field checked against the real files;
//! the later `v35` resource type table is a wider relative):
//!
//! ```text
//! "Unreal Resource\0"
//! "[REFERENCED NAMES]"            names: char[16] + u16
//! "[IMPORTED RESOURCES]"
//! "[EXPORTED RESOURCE DATA]"      data blobs, back to back
//! "[EXPORTED RESOURCE HEADERS]"   type-specific headers, back to back
//! "[EXPORTED RESOURCE TABLE]"     54 bytes per resource:
//!     char name[16]; u16 index; u8 type; u8 0xFF; u8[6] 0;
//!     u32 header_size; u8[8] 0; u32 data_offset; u32 data_size; u8[8] 0
//! "[SUMMARY]"                     72-byte trailer:
//!     u16 version (1); u16 resources; u16 imports; u16 names;
//!     u32 names_offset; u32 imports_offset; u32 headers_offset;
//!     u32 table_offset; u8[32] 0; "Unreal Resource\0"
//! ```
//!
//! Resource headers used here:
//!
//! ```text
//! Texture (5), 68 bytes:  u16 width; u16 height; ...   data: width*height
//!                         palette indices (no mips, no palette of its own)
//! Palette (7),  8 bytes:  data: 256 * (r, g, b, 0)
//! Mesh (14),  122 bytes:  u16 tris, max; u16 verts, max; u16 frames, max;
//!                         u16 seqs, max; u8[8]; i32 origin[3];
//!                         u16 pitch, yaw, roll; i16 bound[8]; u8[64]
//!   data: max_tris * 16-byte triangle (the `.3d` polygon),
//!         max_frames * max_verts * u32 packed 11/11/10 vertex,
//!         max_frames * 16-byte bound,
//!         max_seqs * 40 bytes (u16 number, start, frames, rate; u8[32])
//! MeshMap (32), 24 bytes: u16 mesh; u16 slots (16); u16 0xFFFF; u16 0;
//!                         f32 scale[3]; u32 0   data: u16 texture[16]
//! ```
//!
//! A mesh is the `.3d` pair with the import script baked in, so it goes
//! through [`super::read_vertex_mesh`] and the loose-model placement.

use std::ops::Range;
use std::path::Path;

use super::loose_model::{find_ci, place, LooseModel, ScriptMesh};
use crate::error::{ParseError, Result};
use crate::ir::material::{PF_MASKED, PF_TWO_SIDED};
use crate::ir::{IrMorphSequence, IrTexture, IrTextureMip};

const TAG: &[u8] = b"Unreal Resource";
const SUMMARY_MARK: &[u8] = b"[SUMMARY]";
const TRAILER_SIZE: usize = 72;
const ENTRY_SIZE: usize = 54;
/// Material slot offset given to masked triangles (a mesh map has 16 slots).
const MASKED_SLOT: u8 = 16;

pub const RES_TEXTURE: u8 = 5;
pub const RES_PALETTE: u8 = 7;
pub const RES_MESH: u8 = 14;
pub const RES_MESH_MAP: u8 = 32;

/// Name of a resource type number. 1-35 match the later
/// `v35` `EResourceType` table (the numbers did not move); 15 is `SVECTORS` in the
/// September 1995 executable.
pub fn type_name(type_id: u8) -> &'static str {
    match type_id {
        1 => "Buffer",
        3 => "Array",
        4 => "TextBuffer",
        5 => "Texture",
        6 => "Font",
        7 => "Palette",
        9 => "Script",
        10 => "Class",
        11 => "ActorList",
        12 => "Sound",
        14 => "Mesh",
        15 => "SVectors",
        16 => "Vectors",
        17 => "BspNodes",
        18 => "BspSurfs",
        19 => "LightMesh",
        20 => "Polys",
        21 => "Model",
        22 => "Level",
        25 => "Camera",
        28 => "Player",
        29 => "VertPool",
        30 => "Ambient",
        31 => "TransBuffer",
        32 => "MeshMap",
        33 => "Bounds",
        34 => "Terrain",
        35 => "Enum",
        _ => "Unknown",
    }
}

/// One resource of the file's table.
#[derive(Debug, Clone, PartialEq)]
pub struct Resource {
    pub name: String,
    /// Number other resources refer to it by.
    pub index: u16,
    pub type_id: u8,
    /// Byte range of the type-specific header.
    pub header: Range<usize>,
    /// Byte range of the data.
    pub data: Range<usize>,
}

/// The table of an "Unreal Resource" file.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceFile {
    pub version: u16,
    pub resources: Vec<Resource>,
}

fn bad(offset: usize, message: impl Into<String>) -> ParseError {
    ParseError::InvalidData {
        offset: offset as u64,
        message: message.into(),
    }
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> usize {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as usize
}

/// Whether `head` (the first bytes of a file) starts an "Unreal Resource" file.
pub fn is_unreal_resource(head: &[u8]) -> bool {
    head.starts_with(TAG)
}

/// Whether the file at `path` is an "Unreal Resource" file.
pub fn is_unreal_resource_path(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 15];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok()
        && is_unreal_resource(&head)
}

impl ResourceFile {
    pub fn parse(data: &[u8]) -> Result<Self> {
        if !is_unreal_resource(data) {
            return Err(bad(0, "not an \"Unreal Resource\" file"));
        }
        let trailer = data
            .len()
            .checked_sub(TRAILER_SIZE)
            .filter(|&t| t >= SUMMARY_MARK.len() && data[..t].ends_with(SUMMARY_MARK))
            .ok_or_else(|| bad(data.len(), "no [SUMMARY] trailer at the end of the file"))?;
        let version = u16_at(data, trailer);
        if version != 1 {
            return Err(ParseError::Unsupported(format!(
                "Unreal Resource file version {version} (only the 1995 version 1 is read)"
            )));
        }
        let count = u16_at(data, trailer + 2) as usize;
        let mut header_at = u32_at(data, trailer + 16);
        let table = u32_at(data, trailer + 20);
        if table + count * ENTRY_SIZE > trailer {
            return Err(bad(trailer + 20, "resource table runs past the trailer"));
        }
        let mut resources = Vec::with_capacity(count);
        for i in 0..count {
            let at = table + i * ENTRY_SIZE;
            let e = &data[at..at + ENTRY_SIZE];
            let name_len = e[..16].iter().position(|&c| c == 0).unwrap_or(16);
            let header_size = u32_at(e, 26);
            let (data_at, data_size) = (u32_at(e, 38), u32_at(e, 42));
            if header_at + header_size > table || data_at + data_size > data.len() {
                return Err(bad(at, format!("resource {i} lies outside the file")));
            }
            resources.push(Resource {
                name: String::from_utf8_lossy(&e[..name_len]).into_owned(),
                index: u16_at(e, 16),
                type_id: e[18],
                header: header_at..header_at + header_size,
                data: data_at..data_at + data_size,
            });
            header_at += header_size;
        }
        Ok(Self { version, resources })
    }

    fn by_index(&self, index: u16) -> Option<&Resource> {
        self.resources.iter().find(|r| r.index == index)
    }

    /// Resources of one type, in file order.
    pub fn of_type(&self, type_id: u8) -> impl Iterator<Item = &Resource> {
        self.resources.iter().filter(move |r| r.type_id == type_id)
    }

    /// The file's own palette: 256 `(r, g, b, 0)` entries.
    pub fn palette<'a>(&self, data: &'a [u8]) -> Option<&'a [u8]> {
        let p = &data[self.of_type(RES_PALETTE).next()?.data.clone()];
        (p.len() >= 1024).then_some(p)
    }

    /// Decode a texture resource. Without a `palette` the indices become greys.
    pub fn texture(
        &self,
        data: &[u8],
        res: &Resource,
        palette: Option<&[u8]>,
    ) -> Result<IrTexture> {
        self.decode_texture(data, res, palette, Fill::Keep)
    }

    /// `Fill::Clear` makes the background see-through: index 0 and the
    /// palette's reserved 240-245 run (bright cyan), the two fills the skins
    /// use around claws, teeth and hair. `Fill::Pad` paints the cyan fill
    /// with the nearest skin colour instead, so an opaque triangle whose
    /// edge runs along the fill does not pick cyan up when filtered.
    fn decode_texture(
        &self,
        data: &[u8],
        res: &Resource,
        palette: Option<&[u8]>,
        fill: Fill,
    ) -> Result<IrTexture> {
        let masked = fill == Fill::Clear;
        let h = &data[res.header.clone()];
        if res.type_id != RES_TEXTURE || h.len() < 4 {
            return Err(bad(
                res.header.start,
                format!("{} is not a texture", res.name),
            ));
        }
        let (w, height) = (u16_at(h, 0) as usize, u16_at(h, 2) as usize);
        let pixels = &data[res.data.clone()];
        if w == 0 || height == 0 || pixels.len() < w * height {
            return Err(bad(
                res.data.start,
                format!(
                    "texture {} is {w}x{height} but holds {} bytes",
                    res.name,
                    pixels.len()
                ),
            ));
        }
        let padded;
        let pixels = if fill == Fill::Pad {
            padded = pad_fill(&pixels[..w * height], w);
            &padded
        } else {
            pixels
        };
        let mut rgba = Vec::with_capacity(w * height * 4);
        for &i in &pixels[..w * height] {
            match palette {
                Some(p) => rgba.extend_from_slice(&p[i as usize * 4..i as usize * 4 + 3]),
                None => rgba.extend_from_slice(&[i; 3]),
            }
            let clear = masked && (i == 0 || is_cyan_fill(i));
            rgba.push(if clear { 0 } else { 255 });
        }
        // The masked copy is a different picture: keep its file name apart.
        let suffix = if masked { "_Masked" } else { "" };
        let mut t = IrTexture::new(format!("{}{suffix}", res.name));
        t.masked = masked;
        t.two_sided = masked;
        t.width = w as u32;
        t.height = height as u32;
        t.mips = vec![IrTextureMip::new(w as u32, height as u32, rgba)?];
        Ok(t)
    }

    /// Mesh `asset` (a mesh or mesh map name; the first mesh when `None`),
    /// placed and scaled as its mesh map draws it, with one skin per material
    /// slot.
    pub fn model(
        &self,
        data: &[u8],
        asset: Option<&str>,
        palette: Option<&[u8]>,
    ) -> Result<(crate::ir::IrSkeletalMesh, Vec<Option<IrTexture>>)> {
        let maps = || self.of_type(RES_MESH_MAP).filter(|m| m.header.len() >= 24);
        let requested = asset.and_then(|name| maps().find(|m| m.name.eq_ignore_ascii_case(name)));
        let res = self
            .of_type(RES_MESH)
            .find(|m| match requested {
                Some(map) => m.index == u16_at(data, map.header.start),
                None => asset.is_none_or(|name| m.name.eq_ignore_ascii_case(name)),
            })
            .ok_or_else(|| {
                let names: Vec<&str> = self.of_type(RES_MESH).map(|m| m.name.as_str()).collect();
                ParseError::Unsupported(match (asset, names.is_empty()) {
                    (_, true) => "this Unreal Resource file holds no mesh".into(),
                    (a, false) => format!(
                        "no mesh {:?} in this Unreal Resource file; it holds: {}",
                        a.unwrap_or_default(),
                        names.join(", ")
                    ),
                })
            })?;

        let h = &data[res.header.clone()];
        if h.len() < 58 {
            return Err(bad(
                res.header.start,
                "mesh header is shorter than 58 bytes",
            ));
        }
        let n = |i: usize| u16_at(h, i * 2) as usize;
        let (tris, max_tris, verts, max_verts) = (n(0), n(1), n(2), n(3));
        let (frames, max_frames, seqs, max_seqs) = (n(4), n(5), n(6), n(7));
        let body = &data[res.data.clone()];
        let frames_at = max_tris * 16;
        let seqs_at = frames_at + max_frames * max_verts * 4 + max_frames * 16;
        if tris > max_tris
            || verts > max_verts
            || frames > max_frames
            || seqs > max_seqs
            || verts * 4 > u16::MAX as usize
            || seqs_at + max_seqs * 40 > body.len()
        {
            return Err(bad(
                res.header.start,
                format!("mesh {} counts do not fit its data", res.name),
            ));
        }

        // The same bytes as a `.3d` pair: 48-byte header + polygons, and
        // 4-byte header + packed frames.
        let mut d3 = vec![0u8; 48];
        d3[..2].copy_from_slice(&(tris as u16).to_le_bytes());
        d3[2..4].copy_from_slice(&(verts as u16).to_le_bytes());
        d3.extend_from_slice(&body[..tris * 16]);
        // Masked triangles (type 3) get a material of their own: slot + 16.
        for tri in d3[48..].as_chunks_mut::<16>().0 {
            if tri[6] == 3 && tri[14] < MASKED_SLOT {
                tri[14] += MASKED_SLOT;
            }
        }
        let mut a3 = Vec::with_capacity(4 + frames * verts * 4);
        a3.extend_from_slice(&(frames as u16).to_le_bytes());
        a3.extend_from_slice(&((verts * 4) as u16).to_le_bytes());
        for f in 0..frames {
            let at = frames_at + f * max_verts * 4;
            a3.extend_from_slice(&body[at..at + verts * 4]);
        }
        let mut mesh = super::read_vertex_mesh(&d3, &a3)?;
        mesh.name = res.name.clone();

        // Sequences carry a number, not a name (the November 1995 import
        // scripts call the first two Walk and Fly).
        let frames = frames as u32;
        if frames > 1 {
            mesh.morph_sequences.push(IrMorphSequence {
                name: "All".into(),
                start_frame: 0,
                num_frames: frames,
                rate: 30.0,
            });
        }
        for s in 0..seqs {
            let at = seqs_at + s * 40;
            let (start, count) = (u16_at(body, at + 2) as u32, u16_at(body, at + 4) as u32);
            if start < frames && count > 0 {
                mesh.morph_sequences.push(IrMorphSequence {
                    name: format!("Seq{}", u16_at(body, at)),
                    start_frame: start,
                    num_frames: count.min(frames - start),
                    rate: 30.0,
                });
            }
        }

        let i32_at = |o: usize| i32::from_le_bytes([h[o], h[o + 1], h[o + 2], h[o + 3]]);
        let map = requested.or_else(|| maps().find(|m| u16_at(data, m.header.start) == res.index));
        let map_header = map.map(|m| &data[m.header.clone()]);
        let f32_at = |b: &[u8], o: usize| f32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        place(
            &mut mesh,
            &ScriptMesh {
                origin: [24, 28, 32].map(|o| i32_at(o) as f32),
                rotation: [36, 38, 40].map(|o| u16_at(h, o) as i32),
                scale: map_header.map(|m| [8, 12, 16].map(|o| f32_at(m, o))),
                ..Default::default()
            },
        );

        let slots = map.map(|m| &data[m.data.clone()]).unwrap_or_default();
        let textures = mesh
            .materials
            .iter_mut()
            .map(|mat| {
                let masked = mat.skin_index >= MASKED_SLOT as i32;
                if masked {
                    mat.poly_flags = PF_MASKED | PF_TWO_SIDED;
                }
                let at = (mat.skin_index.max(0) as usize % MASKED_SLOT as usize) * 2;
                let tex = self.by_index(u16_at(slots.get(at..at + 2)?, 0))?;
                let fill = if masked { Fill::Clear } else { Fill::Pad };
                self.decode_texture(data, tex, palette, fill).ok()
            })
            .collect();
        Ok((mesh, textures))
    }
}

/// What to do with a skin's background fill.
#[derive(Clone, Copy, PartialEq)]
enum Fill {
    Keep,
    Clear,
    Pad,
}

/// The palette's reserved bright-cyan run, the fill between skin parts.
fn is_cyan_fill(index: u8) -> bool {
    (240..=245).contains(&index)
}

/// `indices` (rows of `width`) with every cyan fill texel replaced by the
/// nearest other texel, spreading outwards from the skin parts.
fn pad_fill(indices: &[u8], width: usize) -> Vec<u8> {
    let mut out = indices.to_vec();
    let mut edge: Vec<usize> = (0..out.len()).filter(|&i| !is_cyan_fill(out[i])).collect();
    while !edge.is_empty() {
        let mut next = Vec::new();
        for at in edge {
            let x = at % width;
            let around = [
                (x > 0).then(|| at - 1),
                (x + 1 < width).then(|| at + 1),
                at.checked_sub(width),
                Some(at + width).filter(|&i| i < out.len()),
            ];
            for i in around.into_iter().flatten() {
                if is_cyan_fill(out[i]) {
                    out[i] = out[at];
                    next.push(i);
                }
            }
        }
        edge = next;
    }
    out
}

/// The palette textures of the file at `path` are drawn with: its own, else
/// the one in the `GRAPHICS.UNR` next to it (the engine's one global palette).
pub fn palette_for(path: &Path, file: &ResourceFile, data: &[u8]) -> Option<Vec<u8>> {
    if let Some(p) = file.palette(data) {
        return Some(p.to_vec());
    }
    let graphics = std::fs::read(find_ci(path.parent()?, "GRAPHICS.UNR")?).ok()?;
    let other = ResourceFile::parse(&graphics).ok()?;
    other.palette(&graphics).map(<[u8]>::to_vec)
}

/// Decode the textures of the "Unreal Resource" file at `path`: the one called
/// `name`, or all of them.
pub fn load_resource_textures(path: &Path, name: Option<&str>) -> Result<Vec<IrTexture>> {
    let data = std::fs::read(path)?;
    let file = ResourceFile::parse(&data)?;
    let palette = palette_for(path, &file, &data);
    let textures: Vec<IrTexture> = file
        .of_type(RES_TEXTURE)
        .filter(|r| name.is_none_or(|n| r.name.eq_ignore_ascii_case(n)))
        .map(|r| file.texture(&data, r, palette.as_deref()))
        .collect::<Result<_>>()?;
    if textures.is_empty() {
        let names: Vec<&str> = file.of_type(RES_TEXTURE).map(|r| r.name.as_str()).collect();
        return Err(ParseError::Unsupported(format!(
            "no texture {:?} in this Unreal Resource file; it holds: {}",
            name.unwrap_or_default(),
            names.join(", ")
        )));
    }
    Ok(textures)
}

/// Open mesh `asset` of the "Unreal Resource" file at `path`.
pub fn load_resource_model(path: &Path, asset: Option<&str>) -> Result<LooseModel> {
    let data = std::fs::read(path)?;
    let file = ResourceFile::parse(&data)?;
    let palette = palette_for(path, &file, &data);
    let (mesh, slot_textures) = file.model(&data, asset, palette.as_deref())?;
    Ok(LooseModel {
        mesh,
        slot_textures,
        data_path: path.to_path_buf(),
        anim_path: None,
        script: Some(path.to_path_buf()),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A file with a palette, a 2x1 texture, a one-triangle two-frame mesh
    /// and its mesh map.
    pub(crate) fn sample() -> Vec<u8> {
        let mut palette = vec![0u8; 1024];
        palette[4..7].copy_from_slice(&[10, 20, 30]);
        palette[8..11].copy_from_slice(&[40, 50, 60]);

        let mut tex_header = vec![0u8; 68];
        tex_header[..4].copy_from_slice(&[2, 0, 1, 0]);

        let mut mesh_header = vec![0u8; 122];
        for (i, v) in [1u16, 1, 3, 3, 2, 2, 1, 1].into_iter().enumerate() {
            mesh_header[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
        }
        mesh_header[24..28].copy_from_slice(&8i32.to_le_bytes()); // origin X
        let mut mesh_data = vec![0, 0, 1, 0, 2, 0, 0, 0, 0, 0, 255, 0, 0, 255, 5, 0];
        // Packed X of the three vertices: frame 0, then frame 1.
        for x in [8u32, 16, 24, 8, 16, 32] {
            mesh_data.extend_from_slice(&x.to_le_bytes());
        }
        mesh_data.extend_from_slice(&[0u8; 2 * 16]);
        let mut seq = vec![0u8; 40];
        seq[..6].copy_from_slice(&[7, 0, 1, 0, 1, 0]); // number 7, frame 1, 1 frame
        mesh_data.extend_from_slice(&seq);

        let mut map_header = vec![0u8; 24];
        map_header[..4].copy_from_slice(&[2, 0, 16, 0]); // mesh = resource 2
        for o in [8, 12, 16] {
            map_header[o..o + 4].copy_from_slice(&0.5f32.to_le_bytes());
        }
        let mut map_data = vec![0xFFu8; 32];
        map_data[10..12].copy_from_slice(&[1, 0]); // slot 5 = resource 1

        let parts: [(&str, u8, Vec<u8>, Vec<u8>); 4] = [
            ("Default", RES_PALETTE, vec![0; 8], palette),
            ("Skin", RES_TEXTURE, tex_header, vec![1, 2]),
            ("Thing", RES_MESH, mesh_header, mesh_data),
            ("ThingMap", RES_MESH_MAP, map_header, map_data),
        ];
        let mut out = b"Unreal Resource\0[REFERENCED NAMES][IMPORTED RESOURCES]".to_vec();
        out.extend_from_slice(b"[EXPORTED RESOURCE DATA]");
        let mut table = Vec::new();
        for (i, (name, type_id, header, data)) in parts.iter().enumerate() {
            let mut e = vec![0u8; ENTRY_SIZE];
            e[..name.len()].copy_from_slice(name.as_bytes());
            e[16] = i as u8;
            e[18] = *type_id;
            e[19] = 0xFF;
            e[26..30].copy_from_slice(&(header.len() as u32).to_le_bytes());
            e[38..42].copy_from_slice(&(out.len() as u32).to_le_bytes());
            e[42..46].copy_from_slice(&(data.len() as u32).to_le_bytes());
            table.extend_from_slice(&e);
            out.extend_from_slice(data);
        }
        out.extend_from_slice(b"[EXPORTED RESOURCE HEADERS]");
        let headers_at = out.len() as u32;
        for (_, _, header, _) in &parts {
            out.extend_from_slice(header);
        }
        out.extend_from_slice(b"[EXPORTED RESOURCE TABLE]");
        let table_at = out.len() as u32;
        out.extend_from_slice(&table);
        out.extend_from_slice(SUMMARY_MARK);
        let mut trailer = vec![0u8; TRAILER_SIZE];
        trailer[..4].copy_from_slice(&[1, 0, parts.len() as u8, 0]);
        trailer[16..20].copy_from_slice(&headers_at.to_le_bytes());
        trailer[20..24].copy_from_slice(&table_at.to_le_bytes());
        trailer[56..].copy_from_slice(b"Unreal Resource\0");
        out.extend_from_slice(&trailer);
        out
    }

    #[test]
    fn lists_resources_and_decodes_a_paletted_texture() {
        let data = sample();
        let file = ResourceFile::parse(&data).unwrap();
        let listed: Vec<(&str, &str)> = file
            .resources
            .iter()
            .map(|r| (r.name.as_str(), type_name(r.type_id)))
            .collect();
        assert_eq!(
            listed,
            [
                ("Default", "Palette"),
                ("Skin", "Texture"),
                ("Thing", "Mesh"),
                ("ThingMap", "MeshMap")
            ]
        );
        let tex = file
            .texture(&data, &file.resources[1], file.palette(&data))
            .unwrap();
        assert_eq!((tex.width, tex.height), (2, 1));
        assert_eq!(tex.mips[0].pixels, [10, 20, 30, 255, 40, 50, 60, 255]);
    }

    #[test]
    fn cyan_fill_takes_the_nearest_skin_colour() {
        // 4x2: skin colours 7 and 9 with the reserved cyan run between.
        let padded = pad_fill(&[7, 240, 245, 9, 7, 241, 242, 0], 4);
        assert_eq!(padded, [7, 7, 9, 9, 7, 7, 0, 0]);
        // Nothing but fill: left alone.
        assert_eq!(pad_fill(&[240, 241], 2), [240, 241]);
    }

    #[test]
    fn selects_a_second_map_for_the_same_mesh() {
        let mut data = sample();
        let mut file = ResourceFile::parse(&data).unwrap();
        let mut other = file.resources[3].clone();
        other.name = "Other".into();
        other.index = 4;
        let start = data.len();
        data.extend_from_within(other.header);
        other.header = start..data.len();
        data[start + 8..start + 12].copy_from_slice(&1f32.to_le_bytes());
        other.data = data.len()..data.len() + 32;
        data.extend([0xff; 32]);
        file.resources.push(other);
        for (name, x, skinned) in [("ThingMap", 4.0, true), ("other", 8.0, false)] {
            let (mesh, skins) = file.model(&data, Some(name), file.palette(&data)).unwrap();
            assert_eq!(mesh.vertices[1].position[0], x);
            assert_eq!(skins[0].is_some(), skinned);
        }
    }

    #[test]
    fn reads_a_mesh_with_its_map_scale_skin_and_sequences() {
        let data = sample();
        let file = ResourceFile::parse(&data).unwrap();
        for asset in [None, Some("thing"), Some("ThingMap")] {
            let (mesh, skins) = file.model(&data, asset, file.palette(&data)).unwrap();
            assert_eq!(mesh.name, "Thing");
            assert_eq!(mesh.indices.len(), 3);
            assert_eq!(mesh.morph_targets.len(), 1);
            // (packed X - origin 8) * scale 0.5, for vertices 8, 16, 24.
            let mut xs: Vec<f32> = mesh.vertices.iter().map(|v| v.position[0]).collect();
            xs.sort_by(f32::total_cmp);
            assert_eq!(xs, [0.0, 4.0, 8.0]);
            let seqs: Vec<(&str, u32, u32)> = mesh
                .morph_sequences
                .iter()
                .map(|s| (s.name.as_str(), s.start_frame, s.num_frames))
                .collect();
            assert_eq!(seqs, [("All", 0, 2), ("Seq7", 1, 1)]);
            assert_eq!(mesh.materials[0].skin_index, 5);
            assert_eq!(skins[0].as_ref().unwrap().name, "Skin");
            assert!(!skins[0].as_ref().unwrap().masked);
        }
        // A type 3 triangle is masked: own slot, same skin, index 0 see-through.
        let mut masked = data.clone();
        masked[file.resources[2].data.start + 6] = 3;
        masked[file.resources[1].data.start] = 0;
        let (mesh, skins) = file.model(&masked, None, file.palette(&masked)).unwrap();
        assert_eq!(mesh.materials[0].poly_flags, PF_MASKED | PF_TWO_SIDED);
        let skin = skins[0].as_ref().unwrap();
        assert!(skin.masked && skin.name == "Skin_Masked");
        assert_eq!(skin.mips[0].pixels[3], 0);
        assert_eq!(skin.mips[0].pixels[7], 255);
        let err = file.model(&data, Some("Nobody"), None).unwrap_err();
        assert!(err.to_string().contains("it holds: Thing"), "{err}");
    }

    #[test]
    fn rejects_truncated_and_foreign_files() {
        let data = sample();
        assert!(ResourceFile::parse(&data[..data.len() - 1]).is_err());
        assert!(ResourceFile::parse(b"Unreal Resource\0").is_err());
        assert!(ResourceFile::parse(&[0xC1, 0x83, 0x2A, 0x9E]).is_err());
        let mut newer = data.clone();
        let at = newer.len() - TRAILER_SIZE;
        newer[at] = 9;
        assert!(matches!(
            ResourceFile::parse(&newer),
            Err(ParseError::Unsupported(_))
        ));
    }
}
