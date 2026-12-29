// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Original Xbox XPR1 bundles. The resource table offsets are relative to the
//! end of the 12-byte file header. GPU payload offsets are relative to the
//! start of the sector-aligned data block.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use crate::codecs::texture::dxt::{decode_dxt1, decode_dxt3, decode_dxt5};
use crate::error::{ParseError, Result};
use crate::ir::{IrTexture, IrTextureMip};

const FILE_HEADER_SIZE: usize = 12;
const MAX_XPR_HEADER_BYTES: usize = 16 * 1024 * 1024;
const MAX_XPR_BUNDLE_BYTES: usize = 128 * 1024 * 1024;
const MAX_XPR_NAME_BYTES: usize = 256;
const RESOURCE_TYPE_MASK: u32 = 0x0007_0000;
const PALETTE: u32 = 0x0003_0000;
const TEXTURE: u32 = 0x0004_0000;
const PUSH_BUFFER: u32 = 0x0002_0000;

pub fn is_xpr1(data: &[u8]) -> bool {
    data.starts_with(b"XPR1")
}

fn invalid(offset: usize, message: &str) -> ParseError {
    ParseError::InvalidData {
        offset: offset as u64,
        message: message.into(),
    }
}

fn slice(data: &[u8], offset: usize, size: usize) -> Result<&[u8]> {
    data.get(offset..offset.saturating_add(size))
        .ok_or_else(|| invalid(offset, "XPR1 resource extends past its block"))
}

fn word(data: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        slice(data, offset, 4)?.try_into().unwrap(),
    ))
}

fn block_sizes(header: &[u8], file_size: usize) -> Result<(usize, usize)> {
    if !is_xpr1(header) {
        return Err(invalid(0, "expected XPR1 magic"));
    }
    let total = word(header, 4)? as usize;
    let header_size = word(header, 8)? as usize;
    if !(FILE_HEADER_SIZE + 8..=total).contains(&header_size) || total > file_size {
        return Err(invalid(4, "invalid XPR1 header or total size"));
    }
    Ok((header_size, total))
}

struct Resource<'a> {
    name: &'a str,
    offset: usize,
    descriptor: &'a [u8],
}

fn resources(header: &[u8]) -> Result<Vec<Resource<'_>>> {
    let count = word(header, 0)? as usize;
    let table_size = count
        .checked_mul(8)
        .and_then(|size| size.checked_add(8))
        .filter(|&size| size <= header.len())
        .ok_or_else(|| invalid(0, "invalid XPR1 resource count"))?;
    let entries = &header[4..table_size - 4];
    let mut offsets = Vec::with_capacity(count);
    for entry in entries.as_chunks::<8>().0 {
        offsets.push((word(entry, 0)? as usize, word(entry, 4)? as usize));
    }
    // The bundler writes descriptors in order. Limit reads to each descriptor
    // so a short UMA array record cannot be misread as a Direct3D texture.
    let names_end = offsets.first().map_or(header.len(), |&(_, offset)| offset);
    if !(table_size..=header.len()).contains(&names_end) {
        return Err(invalid(names_end, "invalid XPR1 resource table"));
    }
    offsets
        .iter()
        .enumerate()
        .map(|(i, &(name, offset))| {
            let name = header
                .get(name..names_end)
                .filter(|_| name >= table_size)
                .and_then(|bytes| {
                    bytes
                        .iter()
                        .take(MAX_XPR_NAME_BYTES + 1)
                        .position(|&byte| byte == 0)
                        .map(|end| &bytes[..end])
                })
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .filter(|name| !name.is_empty())
                .ok_or_else(|| invalid(name, "invalid XPR1 resource name"))?;
            let end = offsets.get(i + 1).map_or(header.len(), |&(_, next)| next);
            let descriptor = header
                .get(offset..end)
                .filter(|bytes| bytes.len() >= 8)
                .ok_or_else(|| invalid(offset, "invalid XPR1 resource descriptor"))?;
            Ok(Resource {
                name,
                offset,
                descriptor,
            })
        })
        .collect()
}

pub(super) struct Bundle<'a> {
    resources: Vec<Resource<'a>>,
    header: &'a [u8],
    data: &'a [u8],
}

impl<'a> Bundle<'a> {
    pub(super) fn parse(bytes: &'a [u8]) -> Result<Self> {
        let (header_size, total) = block_sizes(bytes, bytes.len())?;
        let header = &bytes[FILE_HEADER_SIZE..header_size];
        Ok(Self {
            resources: resources(header)?,
            header,
            data: &bytes[header_size..total],
        })
    }

    fn resource(&self, name: &str) -> Option<&Resource<'a>> {
        self.resources
            .iter()
            .find(|resource| resource.name.eq_ignore_ascii_case(name))
    }

    /// UC2 TUmaArray descriptor stores an element count and data-block offset.
    pub(super) fn array(&self, name: &str, stride: usize) -> Result<Option<&'a [u8]>> {
        self.resource(name)
            .map(|resource| {
                let count = word(resource.descriptor, 0)? as usize;
                let offset = word(resource.descriptor, 4)? as usize;
                let size = count
                    .checked_mul(stride)
                    .ok_or_else(|| invalid(offset, "XPR1 array size overflow"))?;
                slice(self.data, offset, size)
            })
            .transpose()
    }

    /// UC2 keeps one precompiled draw per section in cooked static meshes.
    pub(super) fn indices(&self, name: &str, count: usize) -> Result<Option<Vec<u32>>> {
        self.resource(name)
            .map(|resource| {
                let descriptor = resource.descriptor;
                let common = word(descriptor, 0)?;
                if common & RESOURCE_TYPE_MASK != PUSH_BUFFER {
                    return Err(invalid(resource.offset, "expected XPR1 push buffer"));
                }
                let size = word(descriptor, 4)? as usize;
                let offset = word(descriptor, 12)? as usize;
                let commands = if common & 0x8000_0000 != 0 {
                    slice(self.header, resource.offset.saturating_add(offset), size)?
                } else {
                    slice(self.data, offset, size)?
                };
                read_draw_indices(commands, count)
            })
            .transpose()
    }
}

fn read_draw_indices(commands: &[u8], expected: usize) -> Result<Vec<u32>> {
    let mut indices = Vec::new();
    let mut offset = 0;
    while offset < commands.len() {
        let command = word(commands, offset)?;
        let method = command & 0x1fff;
        let count = ((command >> 18) & 0x7ff) as usize;
        offset += 4;
        let payload = slice(commands, offset, count * 4)?;
        match (method, payload) {
            // NV2A SET_BEGIN_END with zero terminates the draw. Runnable
            // push buffers can contain padding and a GPU return after this.
            (0x17fc, [0, 0, 0, 0]) => break,
            // ARRAY_ELEMENT16 packs two vertex indices per command word.
            (0x1800, _) => indices.extend(
                payload
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&pair| u16::from_le_bytes(pair) as u32),
            ),
            // ARRAY_ELEMENT32 is used for the final index of an odd draw.
            (0x1808, _) => indices.extend(
                payload
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&index| u32::from_le_bytes(index)),
            ),
            _ => {}
        }
        offset += payload.len();
    }
    if indices.len() != expected {
        return Err(invalid(
            offset,
            "XPR1 push buffer index count disagrees with section",
        ));
    }
    Ok(indices)
}

fn read_matching_xpr(path: &Path, name: &str, strict_direct: bool) -> Result<Option<Vec<u8>>> {
    let mut file = File::open(path)?;
    let mut prefix = [0; FILE_HEADER_SIZE];
    if let Err(err) = file.read_exact(&mut prefix) {
        if err.kind() == std::io::ErrorKind::UnexpectedEof {
            return if strict_direct {
                Err(invalid(0, "truncated XPR1 header"))
            } else {
                Ok(None)
            };
        }
        return Err(err.into());
    }
    if !is_xpr1(&prefix) {
        return if strict_direct {
            Err(invalid(0, "expected XPR1 magic"))
        } else {
            Ok(None)
        };
    }
    let file_size = usize::try_from(file.metadata()?.len()).unwrap_or(usize::MAX);
    let (header_size, total) = block_sizes(&prefix, file_size)?;
    if header_size > MAX_XPR_HEADER_BYTES {
        return Err(invalid(8, "XPR1 header exceeds maximum allowed size"));
    }
    if total > MAX_XPR_BUNDLE_BYTES {
        return Err(invalid(4, "XPR1 bundle exceeds maximum allowed size"));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(header_size)
        .map_err(|_| invalid(8, "XPR1 header allocation failed"))?;
    bytes.extend_from_slice(&prefix);
    bytes.resize(header_size, 0);
    if let Err(err) = file.read_exact(&mut bytes[FILE_HEADER_SIZE..]) {
        if strict_direct && err.kind() == std::io::ErrorKind::UnexpectedEof {
            return Err(invalid(FILE_HEADER_SIZE, "truncated XPR1 header"));
        }
        return Err(err.into());
    }
    if resources(&bytes[FILE_HEADER_SIZE..])?
        .iter()
        .any(|resource| resource.name.eq_ignore_ascii_case(name))
    {
        bytes
            .try_reserve_exact(total - header_size)
            .map_err(|_| invalid(4, "XPR1 bundle allocation failed"))?;
        bytes.resize(total, 0);
        if let Err(err) = file.read_exact(&mut bytes[header_size..]) {
            if strict_direct && err.kind() == std::io::ErrorKind::UnexpectedEof {
                return Err(invalid(header_size, "truncated XPR1 bundle"));
            }
            return Err(err.into());
        }
        return Ok(Some(bytes));
    }
    Ok(None)
}

/// Find the companion `_uma.xpr` bundle holding `<anim_name>_anim`. Checks
/// `<anim_name>_a_uma.xpr` directly in `source_dir` and `../XboxTextures`
/// (with case-insensitive lookup) before scanning all `_uma.xpr` headers.
pub(super) fn find_anim_bundle(source_dir: &Path, anim_name: &str) -> Result<Vec<u8>> {
    let resource_name = format!("{anim_name}_anim");
    let target = format!("{anim_name}_a_uma.xpr");
    let is_single_normal = |candidate: &str| {
        matches!(
            Path::new(candidate)
                .components()
                .collect::<Vec<_>>()
                .as_slice(),
            [std::path::Component::Normal(_)]
        )
    };
    let safe_name = !anim_name.is_empty()
        && anim_name != "."
        && anim_name != ".."
        && !anim_name.contains(['/', '\\', ':', '\0'])
        && is_single_normal(anim_name)
        && is_single_normal(&target);
    if !safe_name {
        return Err(ParseError::MissingExport {
            name: format!("{resource_name} in the UC2 .xpr companions"),
        });
    }
    let dirs = [source_dir.to_path_buf(), source_dir.join("../XboxTextures")];
    for dir in &dirs {
        let direct = dir.join(&target);
        if direct.is_file() {
            if let Some(bytes) = read_matching_xpr(&direct, &resource_name, true)? {
                return Ok(bytes);
            }
        }
    }
    for dir in &dirs {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        let mut matches = Vec::new();
        for entry in entries {
            let path = entry?.path();
            let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if file_name.eq_ignore_ascii_case(&target) {
                matches.push(path);
            }
        }
        matches.sort();
        for path in matches {
            if let Some(bytes) = read_matching_xpr(&path, &resource_name, true)? {
                return Ok(bytes);
            }
        }
    }
    find_mesh_bundle(source_dir, &resource_name, "_uma.xpr")
}

/// Find a named mesh resource in colocated XPRs or in UC2's XboxTextures
/// directory. Read only the headers of bundles that do not contain the name.
pub(super) fn find_mesh_bundle(source_dir: &Path, name: &str, suffix: &str) -> Result<Vec<u8>> {
    let mut candidates = Vec::new();
    for (dir, sibling) in [
        (source_dir.to_path_buf(), true),
        (source_dir.join("../XboxTextures"), false),
    ] {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        let mut paths = Vec::new();
        for entry in entries {
            let path = entry?.path();
            let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let file_name = file_name.to_ascii_lowercase();
            if (sibling && file_name.ends_with(".xpr")) || file_name.ends_with(suffix) {
                paths.push(path);
            }
        }
        paths.sort();
        candidates.extend(paths);
    }
    for path in candidates {
        match read_matching_xpr(&path, name, false) {
            Ok(Some(bytes)) => return Ok(bytes),
            Ok(None) => {}
            Err(ParseError::InvalidData { .. } | ParseError::UnexpectedEof { .. }) => continue,
            Err(ParseError::Io(err)) if err.kind() == std::io::ErrorKind::UnexpectedEof => continue,
            Err(err) => return Err(err),
        }
    }
    Err(ParseError::MissingExport {
        name: format!("{name} in the UC2 .xpr companions"),
    })
}

/// Decode the supported 2D texture resources of an XPR1 bundle. Resource
/// names come from the bundle. Bundles containing only mesh or animation
/// data yield an empty list.
pub fn read_xpr_textures(data: &[u8]) -> Result<Vec<(String, IrTexture)>> {
    let bundle = Bundle::parse(data)?;
    let palettes: Vec<_> = bundle
        .resources
        .iter()
        .filter(|resource| {
            word(resource.descriptor, 0).is_ok_and(|common| common & RESOURCE_TYPE_MASK == PALETTE)
        })
        .collect();
    // A hostile bundle can hold many P8 textures and palettes, so index the
    // names once. The first palette with a name wins.
    let mut palettes_by_name = HashMap::new();
    for &palette in &palettes {
        palettes_by_name
            .entry(palette.name.to_ascii_lowercase())
            .or_insert(palette);
    }
    const MAX_TOTAL_DECODED_BYTES: usize = 512 * 1024 * 1024;
    let mut total_decoded_bytes = 0usize;
    let mut textures = Vec::new();
    for resource in &bundle.resources {
        let descriptor = resource.descriptor;
        if descriptor.len() < 20 || word(descriptor, 0)? & RESOURCE_TYPE_MASK != TEXTURE {
            continue;
        }
        let format = word(descriptor, 12)?;
        // Bits 4-7 hold dimensionality, bit 2 marks a cube.
        if format & 0xf4 != 0x20 {
            continue;
        }
        let pixel_format = (format >> 8) & 0xff;
        if !matches!(pixel_format, 0x06 | 0x07 | 0x0b | 0x0c | 0x0e | 0x0f | 0x3b) {
            continue;
        }
        let palette = if pixel_format == 0x0b {
            let matching_name = format!("{}_palette", resource.name);
            let palette = palettes_by_name
                .get(&matching_name.to_ascii_lowercase())
                .copied()
                .or(match palettes.as_slice() {
                    [only] => Some(*only),
                    _ => None,
                })
                .ok_or_else(|| {
                    invalid(resource.offset, "XPR1 P8 texture has no matching palette")
                })?;
            let offset = word(palette.descriptor, 4)? as usize;
            let entries = 256 >> (word(palette.descriptor, 0)? >> 30);
            Some(slice(bundle.data, offset, entries * 4)?)
        } else {
            None
        };
        let mut width = 1usize << ((format >> 20) & 0xf);
        let mut height = 1usize << ((format >> 24) & 0xf);
        let mip_count = ((format >> 16) & 0xf).max(1);
        let mut offset = word(descriptor, 4)? as usize;
        let mut texture = IrTexture::new(resource.name);
        for _ in 0..mip_count {
            let decoded_bytes = width
                .checked_mul(height)
                .and_then(|px| px.checked_mul(4))
                .ok_or_else(|| invalid(resource.offset, "XPR1 texture dimensions overflow"))?;
            total_decoded_bytes = total_decoded_bytes
                .checked_add(decoded_bytes)
                .filter(|&n| n <= MAX_TOTAL_DECODED_BYTES)
                .ok_or_else(|| {
                    invalid(
                        resource.offset,
                        "XPR1 bundle exceeds maximum total decoded texture budget",
                    )
                })?;
            let size = match pixel_format {
                0x0c => width.div_ceil(4) * height.div_ceil(4) * 8,
                0x0e | 0x0f => width.div_ceil(4) * height.div_ceil(4) * 16,
                0x0b => width * height,
                _ => width * height * 4,
            };
            let mip = slice(bundle.data, offset, size)?;
            let pixels = match pixel_format {
                0x0c => decode_dxt1(mip, width, height)?,
                0x0e => decode_dxt3(mip, width, height)?,
                0x0f => decode_dxt5(mip, width, height)?,
                _ => decode_swizzled(mip, width, height, pixel_format, palette)?,
            };
            texture.push_mip(IrTextureMip::new(width as u32, height as u32, pixels)?)?;
            width = (width / 2).max(1);
            height = (height / 2).max(1);
            offset += size;
        }
        textures.push((resource.name.to_owned(), texture));
    }
    Ok(textures)
}

fn decode_swizzled(
    mip: &[u8],
    width: usize,
    height: usize,
    format: u32,
    palette: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let mut pixels = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            let i = morton_index(x, y, width, height);
            let color = match palette {
                Some(palette) => slice(palette, usize::from(mip[i]) * 4, 4)?,
                None => &mip[i * 4..i * 4 + 4],
            };
            let rgba = match format {
                0x07 => [color[2], color[1], color[0], 255],
                0x3b => [color[1], color[2], color[3], color[0]],
                _ => [color[2], color[1], color[0], color[3]],
            };
            pixels.extend(rgba);
        }
    }
    Ok(pixels)
}

fn morton_index(x: usize, y: usize, width: usize, height: usize) -> usize {
    let mut index = 0;
    let mut bit = 1;
    let mut shift = 0;
    while bit < width || bit < height {
        if bit < width {
            index |= (((x & bit) != 0) as usize) << shift;
            shift += 1;
        }
        if bit < height {
            index |= (((y & bit) != 0) as usize) << shift;
            shift += 1;
        }
        bit <<= 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    // The same header-relative offsets and data-relative offsets as the UC2
    // bundler, with short blocks to keep the fixtures readable.
    fn xpr(entries: &[(&str, &[u32])], data: &[u8]) -> Vec<u8> {
        let table_size = 8 + entries.len() * 8;
        let mut header = vec![0; table_size];
        header[..4].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        for (i, (name, _)) in entries.iter().enumerate() {
            let offset = header.len() as u32;
            header[4 + i * 8..8 + i * 8].copy_from_slice(&offset.to_le_bytes());
            header.extend_from_slice(name.as_bytes());
            header.push(0);
        }
        header.resize(header.len().next_multiple_of(16), 0);
        for (i, (_, descriptor)) in entries.iter().enumerate() {
            let offset = header.len() as u32;
            header[8 + i * 8..12 + i * 8].copy_from_slice(&offset.to_le_bytes());
            for word in *descriptor {
                header.extend(word.to_le_bytes());
            }
        }
        header.extend(u32::MAX.to_le_bytes());
        let size = (header.len() + FILE_HEADER_SIZE) as u32;
        let mut file = b"XPR1".to_vec();
        file.extend((size + data.len() as u32).to_le_bytes());
        file.extend(size.to_le_bytes());
        file.extend(header);
        file.extend(data);
        file
    }

    #[test]
    fn validates_xpr1_header_and_ignores_uma_animation() {
        assert!(is_xpr1(b"XPR1"));
        assert!(!is_xpr1(b"XPR0"));
        assert!(read_xpr_textures(b"XPR1").is_err());
        let mut bundle = xpr(&[("FlakCannon_anim", &[20_396, 0])], &[0]);
        assert!(read_xpr_textures(&bundle).unwrap().is_empty());
        bundle[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(read_xpr_textures(&bundle).is_err());
    }

    // Many entries can point into one long string, so the scan for each name
    // has to stop somewhere or a small file takes minutes to read.
    #[test]
    fn bounds_resource_name_length() {
        for (len, ok) in [(MAX_XPR_NAME_BYTES, true), (MAX_XPR_NAME_BYTES + 1, false)] {
            let name = "a".repeat(len);
            let file = xpr(&[(name.as_str(), &[4, 0])], &[0]);
            assert_eq!(Bundle::parse(&file).is_ok(), ok, "name of {len} bytes");
        }
    }

    #[test]
    fn decodes_dxt_texture_mips() {
        for (format, alpha) in [
            (0x0c, &[][..]),
            (0x0e, &[255; 8][..]),
            (0x0f, &[255; 8][..]),
        ] {
            let mut block = alpha.to_vec();
            block.extend_from_slice(&[0, 0xf8, 0, 0, 0, 0, 0, 0]); // RGB565 red
            let descriptor = [TEXTURE | 1, 0, 0, 0x0222_0029 | (format << 8), 0];
            let file = xpr(&[("red", &descriptor)], &block.repeat(2));
            let textures = read_xpr_textures(&file).unwrap();
            let (name, texture) = &textures[0];
            assert_eq!(name, "red");
            assert_eq!((texture.width, texture.height), (4, 4));
            assert_eq!(texture.mips[0].pixels, [255, 0, 0, 255].repeat(16));
            assert_eq!(texture.mips[1].pixels, [255, 0, 0, 255].repeat(4));
        }
    }

    #[test]
    fn decodes_rectangular_swizzled_argb_and_p8() {
        let swizzled = [0u8, 1, 4, 5, 2, 3, 6, 7];
        let palette: Vec<_> = (0..=255).flat_map(|i| [0, 0, i, 255]).collect();
        let argb: Vec<_> = swizzled.iter().flat_map(|&i| [0, 0, i, 255]).collect();
        let expected: Vec<_> = (0..8).flat_map(|i| [i, 0, 0, 255]).collect();
        let mut data = argb;
        data.extend(swizzled);
        data.extend(palette);
        let file = xpr(
            &[
                ("argb", &[TEXTURE | 1, 0, 0, 0x0121_0629, 0]),
                ("p8", &[TEXTURE | 1, 32, 0, 0x0121_0b29, 0]),
                ("p8_palette", &[PALETTE | 1, 40, 0]),
            ],
            &data,
        );
        let textures = read_xpr_textures(&file).unwrap();
        assert_eq!(textures.len(), 2);
        for (_, texture) in textures {
            assert_eq!((texture.width, texture.height), (4, 2));
            assert_eq!(texture.mips[0].pixels, expected);
        }
    }

    #[test]
    fn reads_uma_vertices_and_both_push_buffer_locations() {
        let commands = [
            0x0004_17fc,
            5,
            0x4004_1800,
            0x0001_0000,
            0x0004_1808,
            2,
            0x0004_17fc,
            0,
        ];
        let mut data = vec![1; 30];
        data.extend(commands.iter().flat_map(|word: &u32| word.to_le_bytes()));
        let mut cpu = vec![PUSH_BUFFER | 0x8000_0001, 32, 32, 16];
        cpu.extend(commands);
        let xpr = xpr(
            &[
                ("mesh_VS", &[3, 0]),
                ("mesh_0_pb", &cpu),
                ("mesh_1_pb", &[PUSH_BUFFER | 1, 32, 32, 30]),
            ],
            &data,
        );
        let bundle = Bundle::parse(&xpr).unwrap();
        assert_eq!(bundle.array("MESH_VS", 10).unwrap().unwrap(), &[1; 30]);
        for name in ["mesh_0_pb", "mesh_1_pb"] {
            assert_eq!(bundle.indices(name, 3).unwrap().unwrap(), [0, 1, 2]);
            assert!(bundle.indices(name, 4).is_err());
        }
    }

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let id = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "unrealizer-xpr-test-{label}-{}-{nanos}-{id}",
                std::process::id()
            ));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn finds_anim_bundle_direct_case_insensitive_fallback_and_blocks_traversal() {
        let root = TempDir::new("anim");
        let anims = root.0.join("XboxAnimations");
        let textures = root.0.join("XboxTextures");
        std::fs::create_dir_all(&anims).unwrap();
        std::fs::create_dir_all(&textures).unwrap();

        let direct = xpr(&[("FlakCannon_anim", &[4, 0])], &[1, 2, 3, 4]);
        std::fs::write(textures.join("FlakCannon_a_uma.xpr"), &direct).unwrap();
        let found = find_anim_bundle(&anims, "FlakCannon").unwrap();
        assert_eq!(found, direct);

        let mixed = xpr(&[("BioRifle_anim", &[4, 0])], &[5, 6, 7, 8]);
        std::fs::write(textures.join("biorifle_a_uma.xpr"), &mixed).unwrap();
        assert_eq!(find_anim_bundle(&anims, "BioRifle").unwrap(), mixed);

        let fallback = xpr(&[("AltWeapon_anim", &[4, 0])], &[9, 10, 11, 12]);
        std::fs::write(textures.join("shared_pack_uma.xpr"), &fallback).unwrap();
        assert_eq!(find_anim_bundle(&anims, "AltWeapon").unwrap(), fallback);

        assert!(matches!(
            find_anim_bundle(&anims, "NoSuchWeapon"),
            Err(ParseError::MissingExport { .. })
        ));
        assert!(matches!(
            find_anim_bundle(&anims, "../escape"),
            Err(ParseError::MissingExport { .. })
        ));
        for bad_name in ["D:FlakCannon", "C:foo"] {
            #[cfg(not(windows))]
            {
                let poisoned = xpr(
                    &[(format!("{bad_name}_anim").as_str(), &[4, 0])],
                    &[1, 2, 3, 4],
                );
                std::fs::write(textures.join(format!("{bad_name}_a_uma.xpr")), &poisoned).unwrap();
            }
            assert!(
                matches!(
                    find_anim_bundle(&anims, bad_name),
                    Err(ParseError::MissingExport { .. })
                ),
                "expected drive-prefixed name {bad_name:?} to be rejected"
            );
        }
    }

    #[test]
    fn rejects_corrupt_direct_anim_bundle_and_skips_corrupt_fallback_candidates() {
        let root = TempDir::new("corrupt");
        let anims = root.0.join("XboxAnimations");
        let textures = root.0.join("XboxTextures");
        std::fs::create_dir_all(&anims).unwrap();
        std::fs::create_dir_all(&textures).unwrap();

        // Corrupt direct matches return InvalidData rather than silently falling through.
        std::fs::write(textures.join("BadMagic_a_uma.xpr"), b"NOPE0123456789").unwrap();
        assert!(matches!(
            find_anim_bundle(&anims, "BadMagic"),
            Err(ParseError::InvalidData { .. })
        ));
        std::fs::write(textures.join("ShortHdr_a_uma.xpr"), b"XPR1").unwrap();
        assert!(matches!(
            find_anim_bundle(&anims, "ShortHdr"),
            Err(ParseError::InvalidData { .. })
        ));
        std::fs::write(textures.join("badcase_a_uma.xpr"), b"NOPE0123456789").unwrap();
        assert!(matches!(
            find_anim_bundle(&anims, "BadCase"),
            Err(ParseError::InvalidData { .. })
        ));

        // Corrupt unrelated candidates in fallback scan must not block valid companions.
        std::fs::write(
            textures.join("00_bad_table_uma.xpr"),
            b"XPR1\x20\x00\x00\x00\x1c\x00\x00\x00\xff\xff\xff\xff\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00",
        )
        .unwrap();
        let valid = xpr(&[("LaterWeapon_anim", &[4, 0])], &[7, 8, 9, 10]);
        std::fs::write(textures.join("zz_valid_uma.xpr"), &valid).unwrap();
        assert_eq!(find_anim_bundle(&anims, "LaterWeapon").unwrap(), valid);
    }

    #[test]
    fn enforces_xpr_header_and_bundle_size_caps() {
        let root = TempDir::new("caps");
        let big_header_path = root.0.join("big_hdr_uma.xpr");
        let mut hdr_file = File::create(&big_header_path).unwrap();
        let hdr_size = (MAX_XPR_HEADER_BYTES + 4) as u32;
        let mut prefix = b"XPR1".to_vec();
        prefix.extend_from_slice(&hdr_size.to_le_bytes());
        prefix.extend_from_slice(&hdr_size.to_le_bytes());
        std::io::Write::write_all(&mut hdr_file, &prefix).unwrap();
        hdr_file.set_len(hdr_size as u64).unwrap();
        assert!(matches!(
            read_matching_xpr(&big_header_path, "anything", true),
            Err(ParseError::InvalidData { .. })
        ));

        let big_bundle_path = root.0.join("big_bundle_uma.xpr");
        let mut bundle_file = File::create(&big_bundle_path).unwrap();
        let total = (MAX_XPR_BUNDLE_BYTES + 4) as u32;
        let mut prefix = b"XPR1".to_vec();
        prefix.extend_from_slice(&total.to_le_bytes());
        prefix.extend_from_slice(&32u32.to_le_bytes());
        std::io::Write::write_all(&mut bundle_file, &prefix).unwrap();
        bundle_file.set_len(total as u64).unwrap();
        assert!(matches!(
            read_matching_xpr(&big_bundle_path, "anything", true),
            Err(ParseError::InvalidData { .. })
        ));
    }
}
