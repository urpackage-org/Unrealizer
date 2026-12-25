// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Console linear-load streams (`.lin` for UT99 PS2 / Unreal Championship 1,
//! and Dreamcast `*_DC.DAT`): a package's serialized header/tables followed by
//! object bodies recorded in the order the console engine loaded them.
//!
//! Because load-order recordings interleave lazy dependency package headers and
//! preloaded class objects inline into the byte stream, saved export `serial_offset`
//! values point into the virtual PC package rather than the `.lin`/`.dat` file.
//! This module reads package 0's tables sequentially (`Package::parse_sequential`)
//! and recovers the world `UModel` BSP stream (including inline-injection resync
//! inside `Surfs` for mid-stream `Fire.WetTexture` / dependency loads).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::Path;

use flate2::read::ZlibDecoder;

use crate::assets::common::{
    export_class_name, read_property_list_ue12, skip_state_frame, PkgReader, RF_HAS_STACK,
};
use crate::assets::level::{
    assemble_bsp_polys, read_actor_with_light, BspNode, BspSurf, ClassDefaults,
};
use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};
use crate::ir::{IrLevel, IrSkeletalMesh, IrTexture, IrTextureMip};
use crate::package::compact_index::read_compact_index;
use crate::package::{EngineGeneration, ExportEntry, ObjectRef, Package, PACKAGE_FILE_TAG};

/// Upper bound on total decompressed bytes for a UC1 chunked-zlib `.lin` (128 MiB).
const MAX_LINEAR_DECOMPRESSED: usize = 128 << 20;
/// Maximum single UC1 raw chunk size accepted during detection (128 KiB).
const MAX_UC1_RAW_CHUNK: u32 = 0x20_000;
/// Maximum scan window inside a stream to locate Package 0's `PACKAGE_FILE_TAG`.
const MAX_PKG0_SCAN: usize = 65_536;
/// Maximum `PACKAGE_FILE_TAG` candidates probed during Package 0 discovery.
const MAX_PKG0_PROBES: usize = 16;
/// Initial decompression prefix used by fast `inspect_linear` scans (512 KiB).
const INSPECT_DECOMPRESS_PREFIX: usize = 512 * 1024;
/// Maximum UModel header candidates tested per linear stream.
const MAX_MODEL_CANDIDATES: usize = 256;
/// Maximum inline-injection resyncs allowed within one candidate `UModel`.
const MAX_RESYNCS_PER_MODEL: usize = 64;
/// Maximum bytes scanned past an inline preload injection inside `FBspSurf`s.
const MAX_INLINE_SKIP: usize = 300_000;

/// Metadata summary returned by [`inspect_linear`] for CLI `scan` and detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinearSummary {
    pub generation: EngineGeneration,
    pub version: i32,
    pub licensee_version: i32,
    pub compressed: bool,
    pub has_level: bool,
    pub level_name: Option<String>,
    pub export_count: usize,
}

fn bad(offset: usize, message: impl Into<String>) -> ParseError {
    ParseError::InvalidData {
        offset: offset as u64,
        message: message.into(),
    }
}

/// True when `raw` starts with a UC1 chunked zlib frame:
/// `[u32 raw_size][u32 comp_size][zlib 0x78 ...]`.
pub fn is_uc1_chunked_zlib(raw: &[u8]) -> bool {
    if raw.len() < 10 {
        return false;
    }
    let raw_size = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let comp_size = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]) as usize;
    if !(1..=MAX_UC1_RAW_CHUNK).contains(&raw_size) || comp_size < 2 || 8 + comp_size > raw.len() {
        return false;
    }
    raw[8] == 0x78 && u16::from_be_bytes([raw[8], raw[9]]).is_multiple_of(31)
}

/// Decompresses a UC1 chunked zlib `.lin` stream, or returns `raw` borrowed when
/// the stream is already uncompressed (UT99 PS2 `.lin`, Dreamcast `*_DC.DAT`).
pub fn decompress_linear(raw: &[u8]) -> Result<Cow<'_, [u8]>> {
    decompress_linear_limit(raw, MAX_LINEAR_DECOMPRESSED, false)
}

fn decompress_linear_limit(
    raw: &[u8],
    max_out: usize,
    stop_at_limit: bool,
) -> Result<Cow<'_, [u8]>> {
    if !is_uc1_chunked_zlib(raw) {
        return Ok(Cow::Borrowed(raw));
    }

    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        if !out.is_empty() && raw[pos..].iter().all(|&b| b == 0) {
            break;
        }
        if pos + 8 > raw.len() {
            return Err(bad(pos, "truncated UC1 linear chunk header"));
        }
        let raw_size = u32::from_le_bytes([raw[pos], raw[pos + 1], raw[pos + 2], raw[pos + 3]]);
        let comp_size =
            u32::from_le_bytes([raw[pos + 4], raw[pos + 5], raw[pos + 6], raw[pos + 7]]) as usize;
        pos += 8;
        if !(1..=MAX_UC1_RAW_CHUNK).contains(&raw_size)
            || comp_size == 0
            || pos + comp_size > raw.len()
        {
            return Err(bad(
                pos.saturating_sub(8),
                format!("invalid UC1 chunk sizes ({raw_size}, {comp_size})"),
            ));
        }
        let next_total = out
            .len()
            .checked_add(raw_size as usize)
            .ok_or_else(|| bad(pos, "UC1 decompressed size overflow"))?;
        if next_total > max_out {
            if stop_at_limit && !out.is_empty() {
                break;
            }
            return Err(bad(
                pos,
                format!("UC1 linear stream exceeds {max_out} byte limit"),
            ));
        }

        let chunk = &raw[pos..pos + comp_size];
        let mut decoder = ZlibDecoder::new(chunk).take((raw_size as u64) + 1);
        let before = out.len();
        decoder
            .read_to_end(&mut out)
            .map_err(|e| bad(pos, format!("UC1 zlib chunk decompression failed: {e}")))?;
        let produced = out.len() - before;
        if produced != raw_size as usize {
            return Err(bad(
                pos,
                format!("UC1 zlib chunk size mismatch: got {produced}, declared {raw_size}"),
            ));
        }
        pos += comp_size;
        if stop_at_limit && out.len() >= max_out {
            break;
        }
    }

    Ok(Cow::Owned(out))
}

/// Locates and sequentially parses Package 0 inside an already-decompressed
/// linear-load stream. Returns `(package, stream_offset_after_pkg0_tables)`.
pub fn parse_linear_package0(stream: &[u8]) -> Result<(Package, usize)> {
    let tag_bytes = PACKAGE_FILE_TAG.to_le_bytes();
    let scan_end = stream.len().min(MAX_PKG0_SCAN);
    for off in stream[..scan_end]
        .windows(4)
        .enumerate()
        .filter_map(|(i, w)| (w == tag_bytes).then_some(i))
        .take(MAX_PKG0_PROBES)
    {
        let Ok((pkg, consumed)) = Package::parse_sequential(&stream[off..]) else {
            continue;
        };
        if matches!(
            pkg.header.generation,
            EngineGeneration::Ue1 | EngineGeneration::Ue2
        ) && !pkg.names.is_empty()
            && !pkg.exports.is_empty()
            && pkg.names.iter().any(|n| n.name == "None")
        {
            return Ok((pkg, off + consumed));
        }
    }
    Err(bad(
        0,
        "no valid UE1/UE2 sequential package header found in linear-load stream",
    ))
}

/// Inspects raw bytes of a linear-load stream without running the full BSP scan.
pub fn inspect_linear(data: &[u8]) -> Result<LinearSummary> {
    let compressed = is_uc1_chunked_zlib(data);
    let prefix = decompress_linear_limit(data, INSPECT_DECOMPRESS_PREFIX, true)?;
    let (pkg, _) = match parse_linear_package0(&prefix) {
        Ok(res) => res,
        Err(_) if compressed => {
            let full = decompress_linear(data)?;
            return summarize_pkg(&parse_linear_package0(&full)?.0, compressed);
        }
        Err(e) => return Err(e),
    };
    summarize_pkg(&pkg, compressed)
}

fn summarize_pkg(pkg: &Package, compressed: bool) -> Result<LinearSummary> {
    let level_export = pkg
        .exports
        .iter()
        .find(|e| export_class_name(pkg, e).eq_ignore_ascii_case("Level"));
    Ok(LinearSummary {
        generation: pkg.header.generation,
        version: pkg.header.version,
        licensee_version: pkg.header.licensee_version,
        compressed,
        has_level: level_export.is_some(),
        level_name: level_export.map(|e| e.object_name.clone()),
        export_count: pkg.exports.len(),
    })
}

/// Fast check used by `convert_map::is_map` for `.lin` and `.dat` files.
pub fn has_linear_level(path: &Path) -> bool {
    let Ok(raw) = std::fs::read(path) else {
        return false;
    };
    inspect_linear(&raw).is_ok_and(|s| s.has_level)
}

/// UT99 PS2 recordings begin with the virtual UMD size before the level URL.
pub fn is_ps2_linear(data: &[u8]) -> bool {
    data.starts_with(&0x1611_fce0u32.to_le_bytes())
        || data.starts_with(&0x15cf_5d7eu32.to_le_bytes())
}

pub fn is_ps2_linear_path(path: &Path) -> bool {
    let mut prefix = [0; 4];
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lin"))
        && std::fs::File::open(path)
            .and_then(|mut file| file.read_exact(&mut prefix))
            .is_ok()
        && is_ps2_linear(&prefix)
}

pub struct Ps2LinearTexture {
    pub texture: IrTexture,
    /// Logical dimensions used by the BSP even when the top mip was stripped.
    pub source_size: (u32, u32),
    pub(crate) local_export: Option<usize>,
    pub(crate) object_path: Vec<String>,
}

/// Decode the P8 texture bodies recorded in this stream. Resident package
/// tables and palettes may come from the sibling common.lin.
pub fn read_ps2_linear_textures(path: &Path, data: &[u8]) -> Result<Vec<Ps2LinearTexture>> {
    if !is_ps2_linear(data) {
        return Err(bad(0, "expected a UT99 PS2 linear-load stream"));
    }
    let common = if path
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("common.lin"))
    {
        None
    } else {
        let exact = path.with_file_name("common.lin");
        let common = if exact.is_file() {
            Some(exact)
        } else {
            super::ue1::loose_model::find_ci(path.parent().unwrap_or(Path::new(".")), "common.lin")
        };
        common
            .and_then(|p| std::fs::read(p).ok())
            .filter(|bytes| is_ps2_linear(bytes))
    };
    Ok(decode_ps2_linear_textures(data, common.as_deref()))
}

fn ps2_texture_packages(data: &[u8]) -> Vec<(usize, Package)> {
    let mut packages = Vec::new();
    let tag = PACKAGE_FILE_TAG.to_le_bytes();
    let mut pos = 0;
    while let Some(rel) = find_next(&data[pos..], &tag) {
        let start = pos + rel;
        pos = start + tag.len();
        // Reject incidental package tags in texels and object data before parsing tables.
        if !matches!(data.get(pos..pos + 4), Some([68 | 69, 0, 0, 0])) {
            continue;
        }
        if let Ok((pkg, size)) = Package::parse_sequential(&data[start..]) {
            if !pkg.exports.is_empty() && pkg.names.iter().any(|name| name.name == "None") {
                packages.push((start, pkg));
                pos = start + size;
            }
        }
    }
    packages
}

/// Case-folded object path in leaf-to-root order. Import paths additionally
/// contain the owning package as their last component.
pub(crate) fn ps2_object_path(pkg: &Package, mut reference: ObjectRef) -> Option<Vec<String>> {
    let mut path = Vec::new();
    for _ in 0..64 {
        let (name, outer) = match reference {
            ObjectRef::Export(i) => {
                let e = pkg.exports.get(i as usize)?;
                (&e.object_name, e.outer)
            }
            ObjectRef::Import(i) => {
                let i = pkg.imports.get(i as usize)?;
                (&i.object_name, i.outer)
            }
            ObjectRef::Null => return Some(path),
        };
        path.push(name.to_ascii_lowercase());
        reference = outer;
    }
    None
}

fn decode_ps2_linear_textures(data: &[u8], common: Option<&[u8]>) -> Vec<Ps2LinearTexture> {
    let local = ps2_texture_packages(data);
    let resident = common.map(ps2_texture_packages).unwrap_or_default();
    let mut palettes = HashMap::new();
    let tables: Vec<_> = local
        .iter()
        .chain(&resident)
        .enumerate()
        .filter_map(|(table, (start, pkg))| {
            let none = pkg.names.iter().position(|n| n.name == "None")?;
            let mut exports: Vec<_> = pkg
                .exports
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    e.serial_offset > 0
                        && e.serial_size > 0
                        && export_class_name(pkg, e) == "Texture"
                })
                .collect();
            if exports.is_empty() {
                return None;
            }
            exports.sort_unstable_by_key(|(_, e)| e.serial_offset);
            palettes
                .entry(none)
                .or_insert_with(|| ps2_palettes(data, common, none as i32));
            let body_start = if table < local.len() { *start } else { 0 };
            Some((table, body_start, pkg, none, exports))
        })
        .collect();
    let max_skip = tables
        .iter()
        .flat_map(|(_, _, _, _, exports)| exports.iter())
        .map(|(_, e)| e.serial_offset + e.serial_size)
        .max()
        .unwrap_or(0) as usize;

    let mut found = HashSet::new();
    let mut textures = Vec::new();
    for pos in 0..data.len().saturating_sub(13) {
        let Some(mip) = read_ps2_mip(&data[pos..], max_skip) else {
            continue;
        };
        let record = mip.skip - (mip.end - 10);
        // A stripped mip can keep the original skip offset, including the
        // missing count and pixels, or point just after the skip field.
        let removed = if mip.indices.is_empty() {
            let count = (mip.width * mip.height) as usize;
            count + encode_compact_index(count as i32).len()
        } else {
            0
        };
        for virtual_pos in [
            record.checked_sub(removed),
            (removed != 0).then_some(record),
        ]
        .into_iter()
        .flatten()
        {
            for (table, body_start, pkg, none, exports) in &tables {
                let index = exports.partition_point(|(_, e)| e.serial_offset <= virtual_pos as i64);
                let Some((export_index, export)) = index.checked_sub(1).map(|i| exports[i]) else {
                    continue;
                };
                let delta = virtual_pos - export.serial_offset as usize;
                if delta >= export.serial_size as usize || found.contains(&(*table, export_index)) {
                    continue;
                }
                let Some(start) = pos.checked_sub(delta).filter(|s| *s >= *body_start) else {
                    continue;
                };
                let Some((texture, source_size)) =
                    decode_ps2_texture(&data[start..], pkg, export, &palettes[none])
                else {
                    continue;
                };
                found.insert((*table, export_index));
                textures.push(Ps2LinearTexture {
                    texture,
                    source_size,
                    local_export: (*table == 0 && !local.is_empty()).then_some(export_index),
                    object_path: ps2_object_path(pkg, ObjectRef::Export(export_index as u32))
                        .unwrap_or_default(),
                });
            }
        }
    }
    textures
}

struct Ps2Mip<'a> {
    skip: usize,
    end: usize,
    width: u32,
    height: u32,
    indices: &'a [u8],
}

fn ps2_mip_dimensions(data: &[u8], offset: usize) -> Option<(u32, u32)> {
    let d = data.get(offset..offset + 10)?;
    let w = u32::from_le_bytes(d[..4].try_into().ok()?);
    let h = u32::from_le_bytes(d[4..8].try_into().ok()?);
    (d[8] <= 12 && d[9] <= 12 && w == 1 << d[8] && h == 1 << d[9]).then_some((w, h))
}

fn read_ps2_mip(data: &[u8], max_skip: usize) -> Option<Ps2Mip<'_>> {
    let skip = u32::from_le_bytes(data.get(..4)?.try_into().ok()?) as usize;
    if !(4..=max_skip).contains(&skip) {
        return None;
    }
    let mut r = BinaryReader::new(&data[4..]);
    if let Ok(count) = read_compact_index(&mut r) {
        if count > 0 && (count as u32).is_power_of_two() {
            let start = 4 + r.position() as usize;
            let dims = start + count as usize;
            if let Some((width, height)) = ps2_mip_dimensions(data, dims) {
                if count as u32 == width * height && skip >= dims {
                    return Some(Ps2Mip {
                        skip,
                        end: dims + 10,
                        width,
                        height,
                        indices: &data[start..dims],
                    });
                }
            }
        }
    }
    let (width, height) = ps2_mip_dimensions(data, 4)?;
    Some(Ps2Mip {
        skip,
        end: 14,
        width,
        height,
        indices: &[],
    })
}

fn decode_ps2_texture(
    data: &[u8],
    pkg: &Package,
    export: &ExportEntry,
    palettes: &[&[[u8; 4]]],
) -> Option<(IrTexture, (u32, u32))> {
    let size = export.serial_size as usize;
    let virtual_end = export.serial_offset as usize + size;
    let mut r = PkgReader::new(&data[..data.len().min(size)], pkg);
    let props = read_property_list_ue12(&mut r, pkg).ok()?;
    let prop = |name: &str| props.iter().find(|p| p.name == name);
    if prop("Format").and_then(|p| p.as_u8()).unwrap_or(0) != 0 {
        return None;
    }
    let count = r.read_array_count().ok()?;
    if !(1..=13).contains(&count) {
        return None;
    }
    let mut pos = r.pos() as usize;
    let mut removed = 0;
    let mut mips = Vec::new();
    let mut source_size = None;
    let mut previous_size = None;
    for _ in 0..count {
        let mip = read_ps2_mip(data.get(pos..)?, virtual_end)?;
        let shape = (mip.width, mip.height);
        if previous_size.is_some_and(|(w, h): (u32, u32)| shape != ((w / 2).max(1), (h / 2).max(1)))
        {
            return None;
        }
        previous_size = Some(shape);
        source_size.get_or_insert(shape);
        pos += mip.end;
        let expected_skip = export.serial_offset as usize + pos + removed - 10;
        if mip.indices.is_empty() {
            let pixels = (mip.width * mip.height) as usize;
            if mip.skip == expected_skip + pixels + encode_compact_index(pixels as i32).len() {
                removed += mip.skip - expected_skip;
            } else if mip.skip != expected_skip {
                return None;
            }
        } else if mip.skip == expected_skip {
            mips.push(mip);
        } else {
            return None;
        }
    }
    let source_size = source_size?;
    if prop("USize")
        .and_then(|p| p.as_i32())
        .is_some_and(|w| w != source_size.0 as i32)
        || prop("VSize")
            .and_then(|p| p.as_i32())
            .is_some_and(|h| h != source_size.1 as i32)
    {
        return None;
    }

    // Some assets append a second, 4-bit chain. Check its framing but export P8.
    if pos + removed < size {
        pos = skip_ps2_4bit_mips(data, pos, export.serial_offset as usize + removed)?;
    }
    if pos + removed != size {
        return None;
    }
    let color = |name| prop(name).and_then(|p| p.value.get(..3)?.try_into().ok());
    let masked = prop("bMasked").is_some_and(|p| p.bool_value);
    let mut palette = choose_ps2_palette(
        mips.first()?.indices,
        palettes,
        color("MaxColor").unwrap_or([255; 3]),
        color("MipZero").unwrap_or([0; 3]),
    )?
    .to_vec();
    palette[0][3] = if masked { 0 } else { 255 };
    let mut texture = IrTexture::new(&export.object_name);
    texture.masked = masked;
    for mip in mips {
        let pixels = crate::codecs::texture::decode_p8(
            mip.indices,
            &palette,
            mip.width as usize,
            mip.height as usize,
        )
        .ok()?;
        texture
            .push_mip(IrTextureMip {
                width: mip.width,
                height: mip.height,
                pixels,
            })
            .ok()?;
    }
    Some((texture, source_size))
}

fn skip_ps2_4bit_mips(data: &[u8], start: usize, virtual_base: usize) -> Option<usize> {
    let mut r = BinaryReader::new(data.get(start..)?);
    let count = read_compact_index(&mut r).ok()?;
    if !(1..=13).contains(&count) {
        return None;
    }
    for _ in 0..count {
        let skip = r.read_u32().ok()? as usize;
        let len = usize::try_from(read_compact_index(&mut r).ok()?).ok()?;
        r.skip(len).ok()?;
        let end = start + r.position() as usize;
        let (w, h) = ps2_mip_dimensions(data, end)?;
        if skip != virtual_base + end || len != ((w * h / 2) as usize).max(8) {
            return None;
        }
        r.skip(10).ok()?;
    }
    Some(start + r.position() as usize)
}

fn ps2_palettes<'a>(data: &'a [u8], common: Option<&'a [u8]>, none: i32) -> Vec<&'a [[u8; 4]]> {
    let mut tag = encode_compact_index(none);
    tag.extend_from_slice(&[0x40, 0x04]); // compact 256
    let mut palettes = Vec::new();
    for stream in std::iter::once(data).chain(common) {
        let mut pos = 0;
        while let Some(rel) = find_next(&stream[pos..], &tag) {
            pos += rel + tag.len();
            if let Some(bytes) = stream.get(pos..pos + 1024) {
                let (colors, _) = bytes.as_chunks::<4>();
                if colors[1..].iter().all(|c| c[3] == 255) && matches!(colors[0][3], 0 | 255) {
                    palettes.push(colors);
                }
            }
        }
    }
    palettes
}

fn choose_ps2_palette<'a>(
    indices: &[u8],
    palettes: &[&'a [[u8; 4]]],
    max_color: [u8; 3],
    mip_zero: [u8; 3],
) -> Option<&'a [[u8; 4]]> {
    let mut counts = [0u32; 256];
    for &i in indices {
        counts[i as usize] += 1;
    }
    // Palette bodies have no virtual offset. Match the editor's recorded
    // per-channel maximum and mean against only the palette entries in use.
    palettes.iter().copied().min_by_key(|&pal| {
        let mut max = [0; 3];
        let mut sums = [0u64; 3];
        for (&n, color) in counts.iter().zip(pal).filter(|(n, _)| **n != 0) {
            for c in 0..3 {
                max[c] = max[c].max(color[c]);
                sums[c] += u64::from(n) * u64::from(color[c]);
            }
        }
        (0..3)
            .map(|c| {
                let mean_error = if mip_zero == [0; 3] {
                    0
                } else {
                    sums[c].abs_diff(u64::from(mip_zero[c]) * indices.len() as u64)
                };
                u64::from(max[c].abs_diff(max_color[c])) * indices.len() as u64 + mean_error
            })
            .sum::<u64>()
    })
}

/// Reads the world BSP `UModel` from a linear-load stream (UT99 PS2 `.lin`,
/// UT99 Dreamcast `*_DC.DAT`, or UC1 Xbox `.lin`).
pub fn read_linear_level(data: &[u8], fallback_name: &str) -> Result<(Package, IrLevel)> {
    let (pkg, level, _) =
        read_linear_level_with_defaults(data, fallback_name, &mut |_, _| Vec::new())?;
    Ok((pkg, level))
}

type LinearMeshes = HashMap<ObjectRef, IrSkeletalMesh>;

pub(crate) fn read_linear_level_with_defaults(
    data: &[u8],
    fallback_name: &str,
    defaults: &mut dyn FnMut(&Package, ObjectRef) -> ClassDefaults,
) -> Result<(Package, IrLevel, LinearMeshes)> {
    let stream = decompress_linear(data)?;
    let (pkg, body_start) = parse_linear_package0(&stream)?;

    let none_idx = pkg
        .names
        .iter()
        .position(|n| n.name == "None")
        .ok_or_else(|| bad(0, "Package 0 name table missing `None`"))?;
    let level_name = pkg
        .exports
        .iter()
        .find(|e| export_class_name(&pkg, e).eq_ignore_ascii_case("Level"))
        .map(|e| e.object_name.clone())
        .unwrap_or_else(|| fallback_name.to_string());

    let none_bytes = encode_compact_index(none_idx as i32);
    let mut needle = Vec::with_capacity(none_bytes.len() + 41);
    needle.extend_from_slice(&none_bytes);
    needle.resize(none_bytes.len() + 41, 0);

    let mut pos = body_start;
    let mut candidates = 0usize;
    while let Some(rel) = find_next(stream.get(pos..).unwrap_or(&[]), &needle) {
        let match_at = pos + rel;
        let model_off = match_at + none_bytes.len();
        // Inside zero padding (43+ NUL bytes), nv == 0 triggers zero-run skip without burning budget.
        let zero_nv = model_off + 41 < stream.len() && stream[model_off + 41] == 0;
        if zero_nv {
            let skip_zeros = stream[match_at + needle.len()..]
                .iter()
                .take_while(|&&b| b == 0)
                .count();
            // Advance to the start of the final `needle.len()` zeros (or +1 when skip_zeros == 0).
            pos = (match_at + skip_zeros).max(match_at + 1);
            continue;
        }
        candidates += 1;
        if candidates > MAX_MODEL_CANDIDATES {
            break;
        }
        if let Some((bsp, verts_end)) = try_parse_umodel(&stream, model_off, &pkg) {
            let mut level = IrLevel {
                meters_per_uu: crate::ir::meters_per_uu_for_generation(pkg.header.generation),
                name: level_name,
                bsp,
                ..Default::default()
            };
            // Dreamcast v69 map recordings start directly with Package 0.
            if pkg.header.version == 69 && data.starts_with(&PACKAGE_FILE_TAG.to_le_bytes()) {
                read_dreamcast_actors(&stream[verts_end..], &pkg, &mut level, defaults);
            }
            let meshes =
                if pkg.header.generation == EngineGeneration::Ue2 && is_uc1_chunked_zlib(data) {
                    let tail = &stream[verts_end..];
                    read_uc1_actors(tail, &pkg, &mut level, defaults);
                    read_uc1_local_meshes(tail, &pkg, &level)
                } else {
                    HashMap::new()
                };
            return Ok((pkg, level, meshes));
        }
        pos = match_at + 1;
    }

    Err(bad(
        body_start,
        "could not locate world UModel BSP data in linear-load stream",
    ))
}

fn read_dreamcast_actors(
    stream: &[u8],
    pkg: &Package,
    level: &mut IrLevel,
    defaults: &mut dyn FnMut(&Package, ObjectRef) -> ClassDefaults,
) {
    let Some(level_info) = pkg
        .exports
        .iter()
        .position(|e| export_class_name(pkg, e) == "LevelInfo")
        .map(|i| ObjectRef::Export(i as u32))
    else {
        return;
    };
    let mut exports = HashMap::new();
    for export in &pkg.exports {
        if export.flags & RF_HAS_STACK == 0
            || !export.outer.is_null()
            || export.class.is_null()
            || export_class_name(pkg, export) == "Brush"
        {
            continue;
        }
        let Ok(size) = usize::try_from(export.serial_size) else {
            continue;
        };
        // The map's virtual export offsets are unusable. A repeated class and
        // size identifies the type but cannot identify the original name.
        exports
            .entry(export.class)
            .or_insert_with(HashMap::new)
            .entry(size)
            .and_modify(|entry: &mut (_, usize)| {
                entry.0 = None;
                entry.1 += 1;
            })
            .or_insert((Some(export), 1));
    }
    let mut candidates = Vec::new();
    let mut counts = HashMap::new();
    let mut r = BinaryReader::new(stream);
    // Recorded actor bodies have idle state frames with identical Node and
    // StateNode class references followed by the all-enabled probe mask.
    for (mask, _) in stream
        .windows(8)
        .enumerate()
        .filter(|(_, bytes)| *bytes == [0xff; 8])
    {
        // Package object references use at most five compact-index bytes.
        for len in 1..=5 {
            let Some(start) = mask.checked_sub(2 * len) else {
                break;
            };
            if stream[start..start + len] != stream[start + len..mask] {
                continue;
            }
            r.seek(start as u64);
            let Ok(raw_class) = read_compact_index(&mut r) else {
                continue;
            };
            let class = ObjectRef::from_raw(raw_class);
            if r.position() as usize != start + len {
                continue;
            }
            let Some(sizes) = exports.get(&class) else {
                continue;
            };
            // Probe mask, latent action, and idle code offset (-1).
            let props_start = mask + 13;
            if stream.get(props_start - 1) != Some(&0x81) {
                continue;
            }
            let max_size = sizes.keys().copied().max().unwrap_or(0);
            let end = start.saturating_add(max_size).min(stream.len());
            let Some(bytes) = stream.get(props_start..end) else {
                continue;
            };
            let mut props_reader = PkgReader::new(bytes, pkg);
            let Ok(props) = read_property_list_ue12(&mut props_reader, pkg) else {
                continue;
            };
            let size = props_start - start + props_reader.pos() as usize;
            let key = (class, size);
            if sizes.contains_key(&size)
                && props
                    .iter()
                    .any(|p| p.name == "Level" && p.as_object() == Some(level_info))
            {
                candidates.push((start, key));
                *counts.entry(key).or_insert(0) += 1;
            }
        }
    }
    for (start, key @ (class, size)) in candidates {
        let (original, expected) = exports[&class][&size];
        if counts[&key] > expected {
            continue;
        }
        // An ambiguous match still has a verified class and transform.
        let mut export = original
            .cloned()
            .unwrap_or_else(|| crate::package::ExportEntry {
                class,
                super_field: ObjectRef::Null,
                archetype: ObjectRef::Null,
                outer: ObjectRef::Null,
                object_name: format!(
                    "{}_{start:X}",
                    crate::assets::common::object_name(pkg, class)
                ),
                flags: RF_HAS_STACK,
                serial_size: size as i64,
                serial_offset: 0,
            });
        export.serial_offset = start as i64;
        if let Ok((actor, light)) =
            read_actor_with_light(pkg, &export, stream, defaults(pkg, class))
        {
            level.actors.push(actor);
            level.lights.extend(light);
        }
    }
}

fn read_uc1_actors(
    stream: &[u8],
    pkg: &Package,
    level: &mut IrLevel,
    defaults: &mut dyn FnMut(&Package, ObjectRef) -> ClassDefaults,
) {
    let Some(level_info) = pkg
        .exports
        .iter()
        .position(|e| export_class_name(pkg, e).eq_ignore_ascii_case("LevelInfo"))
    else {
        return;
    };
    let level_info = ObjectRef::Export(level_info as u32);
    // Sorted, so the actors always come out in the same order.
    let mut classes = BTreeMap::new();
    for export in &pkg.exports {
        if export.flags & RF_HAS_STACK != 0
            && export.outer.is_null()
            && export.serial_size > 0
            && export_class_name(pkg, export).eq_ignore_ascii_case("StaticMeshActor")
        {
            classes
                .entry(export.class.to_raw())
                .or_insert_with(HashMap::new)
                .entry(export.serial_size as usize)
                .or_insert_with(Vec::new)
                .push(export);
        }
    }

    for (raw_class, exports) in classes {
        let class = ObjectRef::from_raw(raw_class);
        let mut frame = encode_compact_index(raw_class);
        frame.extend_from_within(..);
        frame.extend([0xff; 8]);
        let offset_pos = frame.len() + 4; // Latent action can be nonzero.
        let max_size = exports.keys().copied().max().unwrap_or(0);
        let mut pos = 0;
        let mut candidates = HashMap::new();
        while let Some(rel) = find_next(&stream[pos..], &frame) {
            let start = pos + rel;
            pos = start + frame.len();
            let end = start.saturating_add(max_size).min(stream.len());
            let bytes = &stream[start..end];
            if bytes.get(offset_pos) != Some(&0x81) {
                continue;
            }
            let mut r = PkgReader::new(bytes, pkg);
            let template = exports[&max_size][0];
            let Ok(props) = skip_state_frame(&mut r, template)
                .and_then(|()| read_property_list_ue12(&mut r, pkg))
            else {
                continue;
            };
            let size = r.pos() as usize;
            if !exports.contains_key(&size)
                || !props
                    .iter()
                    .any(|p| p.name == "Level" && p.as_object() == Some(level_info))
            {
                continue;
            }
            let mesh = props
                .iter()
                .find(|p| p.name == "StaticMesh")
                .and_then(|p| p.as_object());
            let is_static_mesh = match mesh {
                Some(ObjectRef::Import(i)) => pkg
                    .imports
                    .get(i as usize)
                    .is_some_and(|e| e.class_name.eq_ignore_ascii_case("StaticMesh")),
                Some(ObjectRef::Export(i)) => pkg
                    .exports
                    .get(i as usize)
                    .is_some_and(|e| export_class_name(pkg, e).eq_ignore_ascii_case("StaticMesh")),
                _ => false,
            };
            if is_static_mesh {
                candidates.entry(size).or_insert_with(Vec::new).push(start);
            }
        }

        let mut placements = Vec::new();
        for (size, offsets) in candidates {
            let matching = &exports[&size];
            if offsets.len() <= matching.len() {
                placements.extend(offsets.into_iter().map(|start| (start, matching)));
            }
        }
        placements.sort_unstable_by_key(|(start, _)| *start);
        for (start, matching) in placements {
            let mut export = matching[0].clone();
            if matching.len() > 1 {
                export.object_name = format!("StaticMeshActor_{start:X}");
            }
            export.serial_offset = start as i64;
            if let Ok(actor) =
                crate::assets::level::read_actor(pkg, &export, stream, defaults(pkg, class))
            {
                level.actors.push(actor);
            }
        }
    }
}

fn read_uc1_local_meshes(stream: &[u8], pkg: &Package, level: &IrLevel) -> LinearMeshes {
    let exports: HashMap<_, _> = level
        .actors
        .iter()
        .filter_map(|actor| {
            let mesh @ ObjectRef::Export(i) = actor.static_mesh? else {
                return None;
            };
            let export = pkg.exports.get(i as usize)?;
            let end = export.serial_offset.checked_add(export.serial_size)?;
            Some((end, (mesh, export)))
        })
        .collect();
    let mut meshes = HashMap::new();
    let Some((_, template)) = exports
        .values()
        .max_by_key(|(_, export)| export.serial_size)
    else {
        return meshes;
    };
    let Some(materials) = pkg.names.iter().position(|n| n.name == "Materials") else {
        return meshes;
    };
    let needle = encode_compact_index(materials as i32);
    let mut pos = 0;
    while let Some(rel) = find_next(&stream[pos..], &needle) {
        let start = pos + rel;
        pos = start + needle.len();
        if !stream.get(pos).is_some_and(|tag| tag & 0xf == 9) {
            continue;
        }
        let end = start
            .saturating_add(template.serial_size as usize)
            .min(stream.len());
        let Some((virtual_end, mut mesh)) =
            crate::assets::ue2::read_uc1_linear_static_mesh(pkg, template, &stream[start..end])
        else {
            continue;
        };
        if let Some(&(reference, export)) = exports.get(&virtual_end) {
            mesh.name.clone_from(&export.object_name);
            meshes.insert(reference, mesh);
            if meshes.len() == exports.len() {
                break;
            }
        }
    }
    meshes
}

fn find_next(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    let first = needle[0];
    let limit = haystack.len() - needle.len();
    let mut i = 0;
    while i <= limit {
        let rel = haystack[i..=limit].iter().position(|&b| b == first)?;
        let pos = i + rel;
        if &haystack[pos..pos + needle.len()] == needle {
            return Some(pos);
        }
        i = pos + 1;
    }
    None
}

fn encode_compact_index(val: i32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut v = val.unsigned_abs();
    let mut b0 = (v & 0x3F) as u8;
    if val < 0 {
        b0 |= 0x80;
    }
    v >>= 6;
    if v != 0 {
        b0 |= 0x40;
    }
    out.push(b0);
    while v != 0 {
        let mut c = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            c |= 0x80;
        }
        out.push(c);
    }
    out
}

struct ClassTables {
    imp_cls: Vec<String>,
    exp_cls: Vec<String>,
}

impl ClassTables {
    fn from_package(pkg: &Package) -> Self {
        let imp_cls = pkg.imports.iter().map(|i| i.class_name.clone()).collect();
        let exp_cls = pkg
            .exports
            .iter()
            .map(|e| export_class_name(pkg, e))
            .collect();
        Self { imp_cls, exp_cls }
    }

    fn is_tex_ref(&self, raw: i32) -> bool {
        if raw == 0 {
            return true;
        }
        let name = if raw < 0 {
            raw.unsigned_abs()
                .checked_sub(1)
                .and_then(|i| self.imp_cls.get(i as usize))
                .map(String::as_str)
        } else {
            raw.checked_sub(1)
                .and_then(|i| self.exp_cls.get(i as usize))
                .map(String::as_str)
        };
        let Some(cls) = name else {
            return false;
        };
        let low = cls.to_ascii_lowercase();
        low.starts_with("tex")
            || low.contains("texture")
            || low.contains("material")
            || low.contains("shader")
            || low.contains("combiner")
            || low.contains("finalblend")
            || low.contains("cubemap")
            || low.contains("modifier")
            || low.contains("fadecolor")
            || low.contains("constantcolor")
    }

    fn is_brush_ref(&self, raw: i32) -> bool {
        if raw == 0 {
            return true;
        }
        if raw < 0 {
            return false;
        }
        let Some(cls) = usize::try_from(raw - 1)
            .ok()
            .and_then(|i| self.exp_cls.get(i))
        else {
            return false;
        };
        let low = cls.to_ascii_lowercase();
        low.contains("brush") || low.contains("mover") || low.contains("volume")
    }
}

fn read_vec3_array(r: &mut BinaryReader<'_>, max_count: usize) -> Option<Vec<[f32; 3]>> {
    let count = read_compact_index(r).ok()?;
    if count < 0 || (count as usize) > max_count {
        return None;
    }
    let n = count as usize;
    let byte_len = n.checked_mul(12)?;
    if r.remaining() < byte_len {
        return None;
    }
    let mut out = Vec::with_capacity(n.min(65_536));
    for _ in 0..n {
        let x = r.read_f32().ok()?;
        let y = r.read_f32().ok()?;
        let z = r.read_f32().ok()?;
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            return None;
        }
        out.push([x, y, z]);
    }
    Some(out)
}

fn try_read_surf_tail(
    r: &mut BinaryReader<'_>,
    tex_raw: i32,
    ue2: bool,
    np: i32,
    nv: i32,
    classes: &ClassTables,
) -> Option<BspSurf> {
    let poly_flags = r.read_u32().ok()?;
    if poly_flags == u32::MAX || (poly_flags & 0xF000_0000) != 0 {
        return None;
    }
    let p_base = read_compact_index(r).ok()?;
    let v_normal = read_compact_index(r).ok()?;
    let v_texture_u = read_compact_index(r).ok()?;
    let v_texture_v = read_compact_index(r).ok()?;
    if !(0 <= p_base && p_base < np && 0 <= v_normal && v_normal < nv)
        || !(0 <= v_texture_u && v_texture_u < nv && 0 <= v_texture_v && v_texture_v < nv)
    {
        return None;
    }
    let (pan_u, pan_v, actor) = if ue2 {
        let _i_brush_poly = read_compact_index(r).ok()?;
        let actor = read_compact_index(r).ok()?;
        r.skip(16 + 4).ok()?; // Plane + LightMapScale
        (0, 0, actor)
    } else {
        let lm = read_compact_index(r).ok()?;
        let bp = read_compact_index(r).ok()?;
        if !(-1..200_000).contains(&lm) || !(-1..200_000).contains(&bp) {
            return None;
        }
        let pu = r.read_i16().ok()?;
        let pv = r.read_i16().ok()?;
        let actor = read_compact_index(r).ok()?;
        (pu, pv, actor)
    };
    if !classes.is_brush_ref(actor) {
        return None;
    }
    Some(BspSurf {
        texture: ObjectRef::from_raw(tex_raw),
        poly_flags,
        p_base,
        v_normal,
        v_texture_u,
        v_texture_v,
        pan_u,
        pan_v,
    })
}

#[allow(clippy::too_many_arguments)]
fn verify_surf_resume(
    stream: &[u8],
    pos_after_tail: usize,
    rem_surfs: usize,
    ue2: bool,
    np: i32,
    nv: i32,
    min_nvt: i32,
    classes: &ClassTables,
) -> bool {
    let mut r = BinaryReader::new(stream);
    r.seek(pos_after_tail as u64);

    let look = rem_surfs.min(6);
    for _ in 0..look {
        let Ok(tex) = read_compact_index(&mut r) else {
            return false;
        };
        if !classes.is_tex_ref(tex) {
            return false;
        }
        if try_read_surf_tail(&mut r, tex, ue2, np, nv, classes).is_none() {
            return false;
        }
    }

    // If fewer than 6 surfaces remained (e.g. injection on the very last surface
    // in dom-osiris.lin), confirm the Verts table immediately follows.
    if rem_surfs < 6 {
        let Ok(nvt) = read_compact_index(&mut r) else {
            return false;
        };
        let min_req = min_nvt.max(10);
        if !(min_req..=1_000_000).contains(&nvt) {
            return false;
        }
        for _ in 0..nvt.min(32) {
            let Ok(pv) = read_compact_index(&mut r) else {
                return false;
            };
            if !(0 <= pv && pv < np) || read_compact_index(&mut r).is_err() {
                return false;
            }
        }
    }
    true
}

fn try_parse_umodel(
    stream: &[u8],
    model_off: usize,
    pkg: &Package,
) -> Option<(Vec<crate::ir::IrBspPoly>, usize)> {
    let mut r = BinaryReader::new(stream);
    r.seek(model_off as u64);
    r.skip(41).ok()?; // FBox (25) + FSphere (16)

    let vectors = read_vec3_array(&mut r, 200_000)?;
    if vectors.len() < 5 {
        return None;
    }
    let points = read_vec3_array(&mut r, 500_000)?;
    if points.len() < 10 {
        return None;
    }
    let nv = vectors.len() as i32;
    let np = points.len() as i32;

    let node_count = read_compact_index(&mut r).ok()?;
    if !(10..=200_000).contains(&node_count) {
        return None;
    }
    let ue2 = pkg.header.generation == EngineGeneration::Ue2;
    let min_node_bytes = if ue2 { 61 } else { 33 };
    if r.remaining() < (node_count as usize).saturating_mul(min_node_bytes) {
        return None;
    }

    let mut nodes = Vec::with_capacity((node_count as usize).min(65_536));
    for _ in 0..node_count {
        r.skip(25).ok()?; // FPlane + ZoneMask + NodeFlags
        let i_vert_pool = read_compact_index(&mut r).ok()?;
        let i_surf = read_compact_index(&mut r).ok()?;
        for _ in 0..5 {
            read_compact_index(&mut r).ok()?;
        }
        if ue2 {
            r.skip(16).ok()?; // ExclusiveSphereBound
        }
        r.skip(2).ok()?; // iZone[2]
        let num_vertices = r.read_u8().ok()?;
        r.skip(8).ok()?; // iLeaf[2]
        if ue2 {
            r.skip(12).ok()?; // iSection, iFirstVertex, iLightMap
        }
        nodes.push(BspNode {
            i_vert_pool,
            i_surf,
            num_vertices,
        });
    }

    let min_nvt = nodes
        .iter()
        .filter(|n| n.num_vertices >= 3)
        .filter_map(|n| n.i_vert_pool.checked_add(n.num_vertices as i32))
        .max()
        .unwrap_or(0);

    let surf_count = read_compact_index(&mut r).ok()?;
    if !(1..=200_000).contains(&surf_count) {
        return None;
    }
    let ns = surf_count as usize;
    let classes = ClassTables::from_package(pkg);
    let mut surfs = Vec::with_capacity(ns.min(65_536));
    let mut resyncs = 0usize;

    for si in 0..ns {
        let tex_raw = read_compact_index(&mut r).ok()?;
        let p_after_tex = r.position() as usize;
        let rem_surfs = ns - si - 1;
        if classes.is_tex_ref(tex_raw) {
            if let Some(surf) = try_read_surf_tail(&mut r, tex_raw, ue2, np, nv, &classes) {
                surfs.push(surf);
                continue;
            }
        }

        resyncs += 1;
        if resyncs > MAX_RESYNCS_PER_MODEL {
            return None;
        }

        // Resync past inline dependency headers / preloaded object bodies.
        let mut recovered = None;
        let limit = (p_after_tex + MAX_INLINE_SKIP).min(stream.len());
        for k in (p_after_tex + 1)..limit {
            let mut probe = BinaryReader::new(stream);
            probe.seek(k as u64);
            let Some(surf) = try_read_surf_tail(&mut probe, tex_raw, ue2, np, nv, &classes) else {
                continue;
            };
            let after = probe.position() as usize;
            if verify_surf_resume(stream, after, rem_surfs, ue2, np, nv, min_nvt, &classes) {
                recovered = Some((surf, after));
                break;
            }
        }
        let (surf, after) = recovered?;
        surfs.push(surf);
        r.seek(after as u64);
    }

    let vert_count = read_compact_index(&mut r).ok()?;
    if !(10..=1_000_000).contains(&vert_count) {
        return None;
    }
    let nvt = vert_count as usize;
    let mut vert_points = Vec::with_capacity(nvt.min(65_536));
    for _ in 0..nvt {
        vert_points.push(read_compact_index(&mut r).ok()?);
        read_compact_index(&mut r).ok()?; // iSide
    }

    let mut good_polys = 0usize;
    for node in &nodes {
        if node.num_vertices < 3 {
            continue;
        }
        let Ok(si) = usize::try_from(node.i_surf) else {
            return None;
        };
        if si >= surfs.len() {
            return None;
        }
        let Ok(vp) = usize::try_from(node.i_vert_pool) else {
            return None;
        };
        let end = vp.checked_add(node.num_vertices as usize)?;
        if end > vert_points.len() {
            return None;
        }
        if !vert_points[vp..end]
            .iter()
            .all(|&pt| usize::try_from(pt).is_ok_and(|i| i < points.len()))
        {
            return None;
        }
        good_polys += 1;
    }
    if good_polys < 5 {
        return None;
    }

    let bsp = assemble_bsp_polys(&vectors, &points, &nodes, &surfs, &vert_points).ok()?;
    Some((bsp, r.position() as usize))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    fn push_ci(out: &mut Vec<u8>, v: i32) {
        out.extend_from_slice(&encode_compact_index(v));
    }

    fn ps2_test_stream(stripped: bool, virtual_hole: bool) -> Vec<u8> {
        let offset = 60_000u32;
        let mut stream = 0x1611_fce0u32.to_le_bytes().to_vec();
        let mut pkg = build_seq_package(69, 0, false, true);
        pkg[20..24].copy_from_slice(&2u32.to_le_bytes());
        let mut body = vec![0, if stripped { 2 } else { 1 }];
        let mut missing = 0;
        if stripped {
            if virtual_hole {
                missing = 17; // compact 16 and a 4x4 mip
            }
            let skip = offset + body.len() as u32 + 4 + missing;
            body.extend_from_slice(&skip.to_le_bytes());
            body.extend_from_slice(&4u32.to_le_bytes());
            body.extend_from_slice(&4u32.to_le_bytes());
            body.extend_from_slice(&[2, 2]);
        }
        let skip = offset + body.len() as u32 + 4 + 1 + 4 + missing;
        body.extend_from_slice(&skip.to_le_bytes());
        body.extend_from_slice(&[4, 1, 2, 3, 0]);
        body.extend_from_slice(&2u32.to_le_bytes());
        body.extend_from_slice(&2u32.to_le_bytes());
        body.extend_from_slice(&[1, 1]);
        pkg.extend_from_slice(&[0x82, 0, 0, 0, 0, 0, 4, 0, 0, 0, 0]); // Texture export
        push_ci(&mut pkg, body.len() as i32 + missing as i32);
        push_ci(&mut pkg, offset as i32);
        stream.extend(pkg);
        stream.extend([0, 0x40, 4]);
        stream.extend([[12, 12, 12, 255]; 256].into_iter().flatten());
        stream.extend(body);
        stream.extend([0, 0x40, 4]);
        let mut palette = [[0, 0, 0, 255]; 256];
        palette[1] = [255, 0, 0, 255];
        palette[2] = [0, 255, 0, 255];
        palette[3] = [0, 0, 255, 255];
        stream.extend(palette.into_iter().flatten());
        stream
    }

    #[test]
    fn recognizes_both_ps2_umd_sizes() {
        for size in [0x1611_fce0u32, 0x15cf_5d7e] {
            let prefix = size.to_le_bytes();
            assert!(is_ps2_linear(&prefix));
            assert!(!is_ps2_linear(&prefix[..3]));
            assert!(!is_ps2_linear(&size.to_be_bytes()));
        }
    }

    #[test]
    fn ps2_linear_decodes_p8_and_selects_palette_by_color() {
        let expected = [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 0, 0, 0, 255];
        for (stripped, virtual_hole) in [(false, false), (true, false), (true, true)] {
            let stream = ps2_test_stream(stripped, virtual_hole);
            let textures = decode_ps2_linear_textures(&stream, None);
            assert_eq!(textures.len(), 1);
            let texture = &textures[0];
            assert_eq!(texture.local_export, Some(1));
            assert_eq!(texture.texture.mips.len(), 1);
            let mip = &texture.texture.mips[0];
            assert_eq!((mip.width, mip.height), (2, 2));
            assert_eq!(mip.pixels, expected);
            assert_eq!(texture.source_size, if stripped { (4, 4) } else { (2, 2) });
        }
    }

    #[test]
    fn ps2_linear_finds_uppercase_common() {
        let dir = crate::assets::test_dir("ps2");
        let mut stream = ps2_test_stream(true, true);
        let mut common = stream[..4].to_vec();
        common.extend(stream.split_off(stream.len() - 1027));
        std::fs::write(dir.join("COMMON.LIN"), common).unwrap();
        let textures = read_ps2_linear_textures(&dir.join("MAP.LIN"), &stream).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(textures[0].texture.mips[0].pixels[..4], [255, 0, 0, 255]);
    }

    #[test]
    fn ps2_linear_uses_resident_palette_and_rejects_truncated_body() {
        let mut stream = ps2_test_stream(true, true);
        let common = stream.split_off(stream.len() - 1027);
        let textures = decode_ps2_linear_textures(&stream, Some(&common));
        assert_eq!(textures[0].texture.mips[0].pixels[..4], [255, 0, 0, 255]);
        stream.pop();
        assert!(decode_ps2_linear_textures(&stream, Some(&common)).is_empty());
    }

    fn build_seq_package(version: i32, licensee: i32, uc1: bool, has_level: bool) -> Vec<u8> {
        let mut names = vec!["None", "Engine", "Level", "Texture"];
        if has_level {
            names.push("MyLevel");
        }
        let mut out = Vec::new();
        out.extend_from_slice(&PACKAGE_FILE_TAG.to_le_bytes());
        out.extend_from_slice(&(version as u16).to_le_bytes());
        out.extend_from_slice(&(licensee as u16).to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes()); // package_flags
        out.extend_from_slice(&(names.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // dummy PC name_offset
        out.extend_from_slice(&(if has_level { 1u32 } else { 0u32 }).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // dummy PC export_offset
        out.extend_from_slice(&2u32.to_le_bytes()); // import_count
        out.extend_from_slice(&0u32.to_le_bytes()); // dummy PC import_offset
        out.extend_from_slice(&[0u8; 16]); // guid
        out.extend_from_slice(&1i32.to_le_bytes()); // generations count
        out.extend_from_slice(&1i32.to_le_bytes());
        out.extend_from_slice(&(names.len() as i32).to_le_bytes());

        // Name table
        for n in &names {
            if uc1 {
                out.extend_from_slice(&(n.len() as u16).to_le_bytes());
                out.extend_from_slice(n.as_bytes());
                out.push(0);
            } else {
                push_ci(&mut out, (n.len() + 1) as i32);
                out.extend_from_slice(n.as_bytes());
                out.push(0);
            }
            out.extend_from_slice(&0u32.to_le_bytes());
        }

        // Imports: [-1]=Engine.Level class, [-2]=Engine.Texture tex
        for (cls_idx, obj_idx) in [(1, 2), (3, 3)] {
            push_ci(&mut out, 1); // Core / Engine package name index
            push_ci(&mut out, cls_idx);
            out.extend_from_slice(&0i32.to_le_bytes());
            push_ci(&mut out, obj_idx);
        }

        // Export [0]: MyLevel (class = import[-1])
        if has_level {
            push_ci(&mut out, -1); // class = import 0 (Level)
            push_ci(&mut out, 0); // super
            out.extend_from_slice(&0i32.to_le_bytes()); // outer
            push_ci(&mut out, 4); // MyLevel
            out.extend_from_slice(&0u32.to_le_bytes()); // object_flags
            push_ci(&mut out, 0); // serial_size
        }

        out
    }

    #[test]
    fn recovers_dreamcast_actor_from_recorded_body() {
        let (mut pkg, _) =
            Package::parse_sequential(&build_seq_package(69, 0, false, true)).unwrap();
        pkg.imports[0].object_name = "LevelInfo".into();
        pkg.imports[1].object_name = "Pickup".into();
        for name in ["Location", "Vector", "Mesh"] {
            pkg.names.push(crate::package::NameTableEntry {
                name: name.into(),
                ..Default::default()
            });
        }
        let mut body = vec![0x82, 0x82];
        body.extend([0xff; 8]);
        body.extend([0; 4]);
        body.extend([0x81, 2, 5, 1, 5, 0x3a, 6]); // Idle frame, Level, Location(Vector).
        for axis in [100f32, 200.0, -50.0] {
            body.extend(axis.to_le_bytes());
        }
        body.extend([7, 5, 0x82, 0]); // Mesh reference, None.
        pkg.exports.push(crate::package::ExportEntry {
            class: ObjectRef::Import(1),
            super_field: ObjectRef::Null,
            archetype: ObjectRef::Null,
            outer: ObjectRef::Null,
            object_name: "Pickup0".into(),
            flags: RF_HAS_STACK,
            serial_size: body.len() as i64,
            serial_offset: 12345,
        });
        let mut stream = vec![0xff; 16];
        stream.extend(&body);
        let mut level = IrLevel::default();
        read_dreamcast_actors(&stream, &pkg, &mut level, &mut |_, _| Vec::new());
        assert_eq!(level.actors.len(), 1);
        assert_eq!(level.actors[0].name, "Pickup0");
        assert_eq!(level.actors[0].location, [100.0, 200.0, -50.0]);
        assert_eq!(level.actors[0].mesh, Some(ObjectRef::Import(1)));
    }

    #[test]
    fn recovers_uc1_static_mesh_actor_from_recorded_body() {
        let (mut pkg, _) =
            Package::parse_sequential(&build_seq_package(119, 30, true, true)).unwrap();
        pkg.imports[0].object_name = "LevelInfo".into();
        pkg.imports[1].object_name = "StaticMeshActor".into();
        let mut mesh = pkg.imports[1].clone();
        mesh.class_name = "StaticMesh".into();
        mesh.object_name = "WallTrim".into();
        pkg.imports.push(mesh);
        let mut skin = pkg.imports[2].clone();
        skin.class_name = "Texture".into();
        skin.object_name = "WallTrimSkin".into();
        pkg.imports.push(skin);
        for name in [
            "StaticMesh",
            "Location",
            "Vector",
            "Rotation",
            "Rotator",
            "DrawScale",
            "DrawScale3D",
            "Skins",
            "Region",
            "PointRegion",
        ] {
            pkg.names.push(crate::package::NameTableEntry {
                name: name.into(),
                ..Default::default()
            });
        }
        let mut body = vec![0x82, 0x82];
        body.extend([0xff; 8]);
        body.extend(0x4a0i32.to_le_bytes()); // Latent action.
        body.extend([0x81, 5, 5, 0x83, 2, 5, 1]); // Idle offset, StaticMesh, Level.
        body.extend([13, 0x5a, 14, 6, 1, 0xff, 0xff, 0xff, 0xff, 0]); // Native PointRegion.
        body.extend([6, 0x3a, 7]);
        for axis in [256f32, 384.0, 192.0] {
            body.extend(axis.to_le_bytes());
        }
        body.extend([8, 0x3a, 9]);
        for angle in [0i32, 16384, 0] {
            body.extend(angle.to_le_bytes());
        }
        body.extend([10, 0x24]);
        body.extend(0.5f32.to_le_bytes());
        body.extend([11, 0x3a, 7]);
        for scale in [2f32, 3.0, 4.0] {
            body.extend(scale.to_le_bytes());
        }
        body.extend([12, 0x29, 3, 0, 0, 0x84, 0]); // Skins[2] then None.
        pkg.exports.push(ExportEntry {
            class: ObjectRef::Import(1),
            super_field: ObjectRef::Null,
            archetype: ObjectRef::Null,
            outer: ObjectRef::Null,
            object_name: "StaticMeshActor32".into(),
            flags: RF_HAS_STACK,
            serial_size: body.len() as i64,
            serial_offset: 433452,
        });

        let mut stream = vec![0xff; 32];
        stream.extend(&body);
        stream.extend(&body[..body.len() - 1]); // Truncated second frame.
        let mut level = IrLevel::default();
        read_uc1_actors(&stream, &pkg, &mut level, &mut |_, _| Vec::new());
        assert_eq!(level.actors.len(), 1);
        let actor = &level.actors[0];
        assert_eq!(actor.name, "StaticMeshActor32");
        assert_eq!(actor.class, "StaticMeshActor");
        assert_eq!(actor.static_mesh, Some(ObjectRef::Import(2)));
        assert_eq!(actor.location, [256.0, 384.0, 192.0]);
        assert_eq!(actor.rotation, [0, 16384, 0]);
        assert_eq!(actor.draw_scale, 0.5);
        assert_eq!(actor.draw_scale3d, [2.0, 3.0, 4.0]);
        assert_eq!(actor.skins, [(2, ObjectRef::Import(3))]);
    }

    fn append_test_umodel(out: &mut Vec<u8>, ue2: bool, mid_inject: bool, last_inject: bool) {
        // None property terminator + 41 zero bytes (FBox + FSphere)
        out.push(0);
        out.extend_from_slice(&[0u8; 41]);

        // Vectors (5 vectors: indices 0..5)
        push_ci(out, 5);
        for v in [
            [0.0f32, 0.0, 1.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, -1.0],
            [0.0, -1.0, 0.0],
        ] {
            for f in v {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }

        // Points (10 points: 0..4 quad + padding up to 10)
        push_ci(out, 10);
        let pts = [
            [0.0f32, 0.0, 0.0],
            [128.0, 0.0, 0.0],
            [128.0, 128.0, 0.0],
            [0.0, 128.0, 0.0],
            [0.0, 0.0, 64.0],
            [64.0, 0.0, 64.0],
            [64.0, 64.0, 64.0],
            [0.0, 64.0, 64.0],
            [10.0, 10.0, 10.0],
            [20.0, 20.0, 20.0],
        ];
        for p in pts {
            for f in p {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }

        // Nodes: 10 nodes (first 5 drawable quads referencing surfs 0..3, remaining 5 leaf markers)
        push_ci(out, 10);
        for i in 0..10i32 {
            out.extend_from_slice(&[0u8; 25]); // FPlane + ZoneMask + NodeFlags
            let (vp, sf, nv) = if i < 5 {
                (i * 4, i % 3, 4u8)
            } else {
                (0, 0, 0u8)
            };
            push_ci(out, vp);
            push_ci(out, sf);
            for _ in 0..5 {
                push_ci(out, -1);
            }
            if ue2 {
                out.extend_from_slice(&[0u8; 16]);
            }
            out.extend_from_slice(&[0u8; 2]); // iZone[2]
            out.push(nv);
            out.extend_from_slice(&[0u8; 8]); // iLeaf[2]
            if ue2 {
                out.extend_from_slice(&[0u8; 12]);
            }
        }

        // Surfs: 3 surfs (surf 1 tests mid-injection, surf 2 tests last-surf injection)
        push_ci(out, 3);
        for si in 0..3usize {
            push_ci(out, -2); // Engine.Texture
            if (si == 1 && mid_inject) || (si == 2 && last_inject) {
                // Simulate inline WetTexture / Fire.u preload header bytes after tex ref!
                out.extend_from_slice(&0x2625_0002u32.to_le_bytes());
                out.extend_from_slice(&[0xFF; 16]);
                out.extend_from_slice(b"INJECTED_FIRE_PACKAGE_DATA_PAD");
            }
            out.extend_from_slice(&0u32.to_le_bytes()); // PolyFlags
            push_ci(out, 0); // pBase
            push_ci(out, 0); // vNormal
            push_ci(out, 1); // vTextureU
            push_ci(out, 2); // vTextureV
            if ue2 {
                push_ci(out, 0); // iBrushPoly
                push_ci(out, 0); // Actor
                out.extend_from_slice(&[0u8; 16]);
                out.extend_from_slice(&1.0f32.to_le_bytes());
            } else {
                push_ci(out, -1); // iLightMap
                push_ci(out, 0); // iBrushPoly
                out.extend_from_slice(&0i16.to_le_bytes()); // pan_u
                out.extend_from_slice(&0i16.to_le_bytes()); // pan_v
                push_ci(out, 0); // Actor
            }
        }

        // Verts: 20 entries (5 * 4)
        push_ci(out, 20);
        for k in 0..20i32 {
            push_ci(out, k % 4);
            push_ci(out, -1);
        }
    }

    fn compress_uc1_chunks(stream: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for chunk in stream.chunks(0x4000) {
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
            enc.write_all(chunk).unwrap();
            let comp = enc.finish().unwrap();
            out.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
            out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            out.extend_from_slice(&comp);
        }
        out
    }

    #[test]
    fn inspects_tables_crossing_a_partial_chunk_limit() {
        let mut stream = build_seq_package(119, 30, true, true);
        let export = stream.split_off(stream.len() - 12);
        stream[28..32].copy_from_slice(&75_002u32.to_le_bytes());
        stream.extend([1, 3, 0, 0, 0, 0, 3].repeat(75_000));
        stream.extend(export);
        // A short first chunk puts the limit inside the final chunk.
        let mut raw = compress_uc1_chunks(&stream[..1]);
        raw.extend(compress_uc1_chunks(&stream[1..]));
        assert!(inspect_linear(&raw).unwrap().compressed);
    }

    #[test]
    fn decompresses_uc1_chunked_zlib_and_rejects_truncation() {
        let payload = vec![0x42u8; 20_000];
        let framed = compress_uc1_chunks(&payload);
        assert!(is_uc1_chunked_zlib(&framed));
        let decoded = decompress_linear(&framed).unwrap();
        assert_eq!(decoded.as_ref(), payload.as_slice());

        let truncated = &framed[..framed.len() - 5];
        assert!(decompress_linear(truncated).is_err());

        // Non-UC1 data passes through borrowed.
        let ps2 = b"\xe0\xfc\x11\x16hello";
        assert!(!is_uc1_chunked_zlib(ps2));
        assert_eq!(decompress_linear(ps2).unwrap().as_ref(), ps2);
    }

    #[test]
    fn parses_ue1_linear_bsp_with_mid_and_last_surf_inline_injections() {
        for (mid_inject, last_inject) in [(true, false), (false, true)] {
            let mut stream = vec![
                0xE0, 0xFC, 0x11, 0x16, 0x09, b'D', b'M', b'-', b'T', b'e', b's', b't', 0,
            ];
            stream.extend_from_slice(&build_seq_package(69, 0, false, true));
            stream.extend_from_slice(&[0xAA; 64]); // ULevel / other bodies
            append_test_umodel(&mut stream, false, mid_inject, last_inject);

            let summary = inspect_linear(&stream).unwrap();
            assert_eq!(summary.generation, EngineGeneration::Ue1);
            assert!(summary.has_level);
            assert!(!summary.compressed);

            let (_pkg, level) = read_linear_level(&stream, "DM-Test").unwrap();
            assert_eq!(level.name, "MyLevel");
            assert_eq!(level.bsp.len(), 5);
            assert_eq!(level.bsp[0].vertices.len(), 4);
        }
    }

    #[test]
    fn parses_ue2_uc1_linear_bsp() {
        let mut stream = vec![0u8; 32];
        stream.extend_from_slice(&build_seq_package(119, 30, true, true));
        stream.extend_from_slice(&[0x55; 32]);
        append_test_umodel(&mut stream, true, false, false);
        let compressed = compress_uc1_chunks(&stream);

        let summary = inspect_linear(&compressed).unwrap();
        assert_eq!(summary.generation, EngineGeneration::Ue2);
        assert!(summary.compressed);
        assert!(summary.has_level);

        let (_pkg, level) = read_linear_level(&compressed, "DM-Gael").unwrap();
        assert_eq!(level.bsp.len(), 5);
    }

    #[test]
    fn handles_zero_padded_uc1_trailer_short_chunk_and_extreme_refs() {
        let payload = vec![0x37u8; 512];
        let mut padded = compress_uc1_chunks(&payload);
        padded.extend_from_slice(&[0u8; 32]);
        assert_eq!(
            decompress_linear(&padded).unwrap().as_ref(),
            payload.as_slice()
        );

        // Short chunk (header claims more bytes than zlib stream yields) errors cleanly.
        let mut mismatched = compress_uc1_chunks(&payload);
        mismatched[0..4].copy_from_slice(&(1024u32).to_le_bytes());
        assert!(decompress_linear(&mismatched).is_err());

        // Zip bomb / declared raw_size mismatch rejects without huge allocation.
        let mut bomb = vec![0u8; 10];
        bomb[0..4].copy_from_slice(&(MAX_UC1_RAW_CHUNK + 1).to_le_bytes());
        bomb[4..8].copy_from_slice(&2u32.to_le_bytes());
        bomb[8..10].copy_from_slice(&[0x78, 0x9c]);
        assert!(!is_uc1_chunked_zlib(&bomb));

        // ClassTables handles i32::MIN safely without signed negation overflow.
        let classes = ClassTables {
            imp_cls: vec!["Texture".into()],
            exp_cls: vec!["Brush".into()],
        };
        assert!(!classes.is_tex_ref(i32::MIN));
        assert!(classes.is_tex_ref(-1));

        // Large zero-padded stream skips zero runs cleanly before finding UModel.
        let mut stream = build_seq_package(69, 0, false, true);
        stream.extend_from_slice(&vec![0u8; 2000]);
        append_test_umodel(&mut stream, false, false, false);
        let (_pkg, level) = read_linear_level(&stream, "ZeroPadded").unwrap();
        assert_eq!(level.bsp.len(), 5);
    }
}
