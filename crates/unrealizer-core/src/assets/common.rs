// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Helpers shared by the UE1/UE2/UE3 character deserializers: a package-aware
//! reader wrapper (`PkgReader`) that carries the engine generation, package
//! version and byte order, the UE primitives not already in
//! `package::primitives`, and the script-property / bounds / `TLazyArray`
//! helpers used by every engine reader.

use std::ops::{Deref, DerefMut};

use crate::binary::{BinaryReader, Endianness};
use crate::error::{ParseError, Result};
use crate::package::compact_index::read_compact_index as read_compact_index_raw;
use crate::package::primitives::{FColor, FRotator, FVector};
use crate::package::{EngineGeneration, ExportEntry, ObjectRef, Package};

/// FQuat: four float32 components (UE1-3 quaternion on-disk form).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FQuat {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

/// FBox: min/max corners + validity byte.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FBox {
    pub min: FVector,
    pub max: FVector,
    pub is_valid: u8,
}

/// FSphere: center + radius.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FSphere {
    pub center: FVector,
    pub radius: f32,
}

/// A `BinaryReader` bound to a package, carrying the version/engine/byte-order
/// context that UE1-3 primitive serialization switches on (the role of
/// UEViewer's `FArchive`). Inherent methods shadow the equivalent
/// lower-level `BinaryReader` methods so the existing readers keep their
/// version-aware signatures.
pub struct PkgReader<'a> {
    r: BinaryReader<'a>,
    pkg: &'a Package,
    /// Package file version (`header.version`).
    pub version: i32,
}

impl<'a> PkgReader<'a> {
    pub fn new(bytes: &'a [u8], pkg: &'a Package) -> Self {
        let endianness = if pkg.reverse_bytes {
            Endianness::Big
        } else {
            Endianness::Little
        };
        PkgReader {
            r: BinaryReader::with_endianness(bytes, endianness),
            pkg,
            version: pkg.header.version,
        }
    }

    pub fn pkg(&self) -> &'a Package {
        self.pkg
    }

    pub fn reader(&self) -> &BinaryReader<'a> {
        &self.r
    }

    pub fn reader_mut(&mut self) -> &mut BinaryReader<'a> {
        &mut self.r
    }

    /// Current read position.
    pub fn pos(&self) -> u64 {
        self.r.position()
    }

    /// Bytes remaining from the current position to the end of the buffer.
    pub fn remaining(&self) -> usize {
        self.r.remaining()
    }

    /// Seek to an absolute position (error rather than clamp on overrun).
    pub fn seek(&mut self, pos: u64) -> Result<()> {
        if pos > self.r.len() as u64 {
            return Err(ParseError::InvalidData {
                offset: self.r.position(),
                message: format!("seek past end of buffer (0x{pos:X} > 0x{:X})", self.r.len()),
            });
        }
        self.r.seek(pos);
        Ok(())
    }

    /// Skip `n` bytes.
    pub fn skip(&mut self, n: u64) -> Result<()> {
        let target = self
            .r
            .position()
            .checked_add(n)
            .ok_or_else(|| ParseError::InvalidData {
                offset: self.r.position(),
                message: "skip overflow".to_string(),
            })?;
        self.seek(target)
    }

    /// Read a UE compact index (variable-length signed int, UE1-3). UC2
    /// (version 145+) dropped the compact index: it is a plain int32 there.
    pub fn read_compact_index(&mut self) -> Result<i32> {
        if self.pkg.header.uses_int32_indices() {
            self.r.read_i32()
        } else {
            read_compact_index_raw(&mut self.r)
        }
    }

    /// Read an FString whose length is a compact index (int32 in UC2).
    pub fn read_fstring(&mut self) -> Result<String> {
        if self.pkg.header.uses_int32_indices() {
            crate::package::primitives::read_fstring_fixed(&mut self.r)
        } else {
            crate::package::primitives::read_fstring_compact(&mut self.r)
        }
    }

    /// Read the name that starts a UE1/UE2 property tag. UC2 (version 148+)
    /// puts a `UseObject` byte before every tag; a set byte followed by a
    /// null object ends the list (UE Viewer `FPropertyTag`).
    pub fn read_tag_name(&mut self, pkg: &Package) -> Result<String> {
        if pkg.header.uses_int32_indices() && pkg.header.version >= 148 {
            let offset = self.r.position();
            if self.r.read_u8()? != 0 {
                if self.r.read_i32()? == 0 {
                    return Ok("None".into());
                }
                return Err(ParseError::Unsupported(format!(
                    "UC2 object-keyed property tag at offset {offset}"
                )));
            }
        }
        read_fname_text(self, pkg)
    }

    /// `FBox`: min, max and (except in UC2 146+) an `IsValid` byte.
    pub fn read_fbox_raw(&mut self) -> Result<FBox> {
        let min = self.read_fvector()?;
        let max = self.read_fvector()?;
        let is_valid = if self.pkg.header.uses_int32_indices() && self.version >= 146 {
            1
        } else {
            self.r.read_u8()?
        };
        Ok(FBox { min, max, is_valid })
    }

    /// Read a UE array count: compact index for UE1/2, int32 for UE3+.
    pub fn read_array_count(&mut self) -> Result<i32> {
        if matches!(
            self.pkg.header.generation,
            EngineGeneration::Ue1 | EngineGeneration::Ue2
        ) {
            self.read_compact_index()
        } else {
            self.r.read_i32()
        }
    }

    /// Read an FName reference `[index, extra]`. UE1/2: compact index.
    /// UE3+: int32 index + (>= 343) int32 extra index. UE4/5: index + extra.
    pub fn read_fname_index(&mut self) -> Result<[i32; 2]> {
        let index = if matches!(
            self.pkg.header.generation,
            EngineGeneration::Ue1 | EngineGeneration::Ue2
        ) {
            self.read_compact_index()?
        } else {
            self.r.read_i32()?
        };
        let extra = if fname_has_extra(self.pkg.header.generation, self.version) {
            self.r.read_i32()?
        } else {
            0
        };
        Ok([index, extra])
    }

    pub fn read_fvector(&mut self) -> Result<FVector> {
        Ok(FVector {
            x: self.r.read_f32()?,
            y: self.r.read_f32()?,
            z: self.r.read_f32()?,
        })
    }

    pub fn read_fquat(&mut self) -> Result<FQuat> {
        Ok(FQuat {
            x: self.r.read_f32()?,
            y: self.r.read_f32()?,
            z: self.r.read_f32()?,
            w: self.r.read_f32()?,
        })
    }

    pub fn read_frotator(&mut self) -> Result<FRotator> {
        Ok(FRotator {
            pitch: self.r.read_i32()?,
            yaw: self.r.read_i32()?,
            roll: self.r.read_i32()?,
        })
    }

    /// UE1-3 vertex color on-disk order: R,G,B,A (differs from the BGRA
    /// `FColor::read` used by UE4/5 property data).
    pub fn read_fcolor(&mut self) -> Result<FColor> {
        Ok(FColor {
            r: self.r.read_u8()?,
            g: self.r.read_u8()?,
            b: self.r.read_u8()?,
            a: self.r.read_u8()?,
        })
    }
}

impl<'a> Deref for PkgReader<'a> {
    type Target = BinaryReader<'a>;

    fn deref(&self) -> &BinaryReader<'a> {
        &self.r
    }
}

impl<'a> DerefMut for PkgReader<'a> {
    fn deref_mut(&mut self) -> &mut BinaryReader<'a> {
        &mut self.r
    }
}

fn fname_has_extra(generation: EngineGeneration, version: i32) -> bool {
    match generation {
        EngineGeneration::Ue1 | EngineGeneration::Ue2 => false,
        EngineGeneration::Ue3 => version >= 343,
        EngineGeneration::Ue4 | EngineGeneration::Ue5 => true,
    }
}

/// Resolve a name-table index to its text.
pub fn name_at(pkg: &Package, index: i32) -> String {
    pkg.names
        .get(index.max(0) as usize)
        .map(|n| n.name.clone())
        .unwrap_or_else(|| "<bad name>".to_string())
}

/// Format an FName reference `[index, extra]` the way UEViewer does:
/// `Name` or `Name_N` when an extra index is set.
pub fn format_name(pkg: &Package, name: [i32; 2]) -> String {
    let base = name_at(pkg, name[0]);
    if name[1] == 0 {
        base
    } else {
        format!("{base}_{}", name[1] - 1)
    }
}

/// A `PkgReader` positioned at the start of an export's serialized bytes.
pub fn export_reader<'a>(
    pkg: &'a Package,
    export: &ExportEntry,
    data: &'a [u8],
) -> Result<PkgReader<'a>> {
    let start = export.serial_offset.max(0) as usize;
    let size = export.serial_size.max(0) as usize;
    let end = start
        .checked_add(size)
        .ok_or_else(|| ParseError::InvalidData {
            offset: start as u64,
            message: "export size overflow".to_string(),
        })?;
    let bytes = data
        .get(start..end)
        .ok_or_else(|| ParseError::UnexpectedEof {
            offset: start as u64,
            needed: size,
            available: data.len().saturating_sub(start),
        })?;
    Ok(PkgReader::new(bytes, pkg))
}

/// Import names from the outermost package to the object. Reject cycles
/// and excessive nesting before joining any names into a path.
pub(crate) fn import_chain(pkg: &Package, mut index: u32) -> Option<Vec<&str>> {
    let mut names = Vec::new();
    for _ in 0..64 {
        let import = pkg.imports.get(index as usize)?;
        names.push(import.object_name.as_str());
        let ObjectRef::Import(parent) = import.outer else {
            names.reverse();
            return Some(names);
        };
        index = parent;
    }
    None
}

pub(crate) fn import_path(pkg: &Package, index: u32) -> Option<String> {
    Some(import_chain(pkg, index)?.join("."))
}

/// Resolve an object reference (`ObjectRef`) to its object name.
pub fn object_name(pkg: &Package, reference: ObjectRef) -> String {
    match reference {
        ObjectRef::Null => "<none>".to_string(),
        ObjectRef::Import(i) => pkg
            .imports
            .get(i as usize)
            .map(|e| e.object_name.clone())
            .unwrap_or_else(|| "<bad import>".to_string()),
        ObjectRef::Export(i) => pkg
            .exports
            .get(i as usize)
            .map(|e| e.object_name.clone())
            .unwrap_or_else(|| "<bad export>".to_string()),
    }
}

/// Resolve the class name of an export (the name of the object its `class`
/// reference points at).
pub fn export_class_name(pkg: &Package, export: &ExportEntry) -> String {
    object_name(pkg, export.class)
}

/// Find the named `StaticMesh` export (case-insensitive), or the package's first
/// `StaticMesh` export when `name` is `None`.
pub fn find_static_mesh_export<'a>(
    pkg: &'a Package,
    name: Option<&str>,
) -> Option<&'a ExportEntry> {
    pkg.exports
        .iter()
        .filter(|e| export_class_name(pkg, e).eq_ignore_ascii_case("StaticMesh"))
        .find(|e| name.is_none_or(|n| e.object_name.eq_ignore_ascii_case(n)))
}

/// Resolve an FName reference to its name-table text.
pub fn read_fname_text(r: &mut PkgReader<'_>, pkg: &Package) -> Result<String> {
    let idx = r.read_fname_index()?;
    Ok(format_name(pkg, idx))
}

/// Read a `UObject*` reference (a package index; compact in UE1/2).
pub fn read_object_ref(r: &mut PkgReader<'_>) -> Result<i32> {
    r.read_compact_index()
}

/// Read a `TLazyArray` element count. Versions > 61 store a leading absolute
/// skip position before the count.
pub fn read_lazy_count(r: &mut PkgReader<'_>) -> Result<i32> {
    if r.version > 61 {
        let _skip_pos = r.read_i32()?;
    }
    r.read_array_count()
}

/// Validate an array count and return it as `usize` (rejecting negative or
/// implausibly large counts on malformed input).
pub fn ensure_count(count: i32, what: &str) -> Result<usize> {
    if !(0..=100_000_000).contains(&count) {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("implausible {what} array count {count}"),
        });
    }
    Ok(count as usize)
}

/// Bound a `Vec::with_capacity` hint by both remaining buffer bytes and 1M
/// items so malformed counts cannot trigger huge eager heap allocations.
pub fn safe_vec_capacity(count: usize, remaining: usize, min_elem_bytes: usize) -> usize {
    count.min(remaining / min_elem_bytes.max(1)).min(1_048_576)
}

/// Skip `count` fixed-size array items of `item_size` bytes.
pub fn skip_fixed(r: &mut PkgReader<'_>, count: i32, item_size: u64) -> Result<()> {
    if count < 0 {
        return Err(ParseError::InvalidData {
            offset: r.pos(),
            message: format!("negative fixed array count {count}"),
        });
    }
    let total = (count as u64)
        .checked_mul(item_size)
        .ok_or_else(|| ParseError::InvalidData {
            offset: r.pos(),
            message: "fixed array size overflow".to_string(),
        })?;
    r.skip(total)
}

/// Read an `FBox` (min + max + validity byte).
pub fn read_fbox(r: &mut PkgReader<'_>) -> Result<FBox> {
    r.read_fbox_raw()
}

/// True when the package uses the pre-v45 early UE1 `UObject::Serialize`
/// layout (unconditional early `FStateFrame` and compact-index Object/Name
/// properties despite `DataSize = 4`).
pub fn is_ue1_legacy_uobject(pkg: &Package) -> bool {
    pkg.header.generation == EngineGeneration::Ue1 && pkg.header.version < 45
}

/// True when every export carries the early `FStateFrame` whether or not
/// `RF_HasStack` is set: UE1 v200 `UObject::Serialize` reads it when
/// `(Flags & RF_HasStack) || Ar.Ver() < 47` (`v45` packages are affected).
fn has_ue1_unconditional_state_frame(pkg: &Package) -> bool {
    pkg.header.generation == EngineGeneration::Ue1 && pkg.header.version < 47
}

/// True when the package appends two `ObjectRef` compact indices (`Parent`
/// and `Group`) immediately after the `"None"` property terminator (`UE1`
/// `version < 56`, e.g. `v35..v42` and `v55` `STrooper.utx`).
pub fn has_ue1_post_none_parent_group(pkg: &Package) -> bool {
    pkg.header.generation == EngineGeneration::Ue1 && pkg.header.version < 56
}

/// True when the package writes the 8-byte `UDatabase` `(Num, Max)` header
/// at the start of every export before `FStateFrame` (UE1 `version < 40`,
/// e.g. `v35` and `v37`).
pub fn is_ue1_early_udatabase(pkg: &Package) -> bool {
    pkg.header.generation == EngineGeneration::Ue1 && pkg.header.version < 40
}

/// Read an `FSphere` (center + radius; radius for version > 61 or UE1 <= 40).
pub fn read_fsphere(r: &mut PkgReader<'_>) -> Result<FSphere> {
    let center = r.read_fvector()?;
    let has_radius =
        r.version > 61 || (r.pkg().header.generation == EngineGeneration::Ue1 && r.version <= 40);
    let radius = if has_radius { r.read_f32()? } else { 0.0 };
    Ok(FSphere { center, radius })
}

const PROP_OBJECT: u8 = 5;
const PROP_NAME: u8 = 6;
const PROP_CLASS: u8 = 8;
const PROP_STRUCT: u8 = 10;
const PROP_BOOL: u8 = 3;
const PROP_ARRAY: u8 = 9;

/// Skip a UE1/2 property-tag list (reads until the "None" FName terminator).
///
/// Native UE1/2 classes still run `UObject::Serialize`, which serializes a
/// self-describing property-tag list *before* any native fields. The character
/// pipeline does not yet model script properties, so this skips them while
/// preserving the exact byte layout (UEViewer `FPropertyTag::operator<<`).
///
/// Property type ids (UE1/2 `EPropType`, `info & 0xF`):
///   1 Byte, 2 Int, 3 Bool, 4 Float, 5 Object, 6 Name, 7 String, 8 Class,
///   9 Array, 10 Struct, 11 Vector, 12 Rotator, 13 Str, 14 Map, 15 FixedArray.
pub fn skip_property_list(r: &mut PkgReader<'_>, pkg: &Package) -> Result<()> {
    let legacy_uobj = is_ue1_legacy_uobject(pkg);
    let post_none_pg = has_ue1_post_none_parent_group(pkg);
    loop {
        let name = r.read_tag_name(pkg)?;
        if name.eq_ignore_ascii_case("none") {
            if post_none_pg {
                let _parent = r.read_compact_index()?;
                let _group = r.read_compact_index()?;
            }
            return Ok(());
        }

        let info = r.read_u8()?;
        let type_id = info & 0x0F;
        let is_array = info & 0x80 != 0;

        // StructProperty carries the struct type's FName.
        if type_id == PROP_STRUCT {
            let _struct_name = read_fname_text(r, pkg)?;
        }

        // DataSize: encoded in bits 4-6 as a size class or an inline width.
        let data_size: i32 = match (info >> 4) & 0x07 {
            0 => 1,
            1 => 2,
            2 => 4,
            3 => 12,
            4 => 16,
            5 => r.read_u8()? as i32,
            6 => r.read_u16()? as i32,
            7 => r.read_i32()?,
            _ => unreachable!(),
        };

        // Array index: variable-length, only for array properties (bool's array
        // flag instead stores the bool value in the tag).
        if type_id != PROP_BOOL && is_array {
            let b = r.read_u8()?;
            if b >= 128 {
                let _b2 = r.read_u8()?;
                if b & 0x40 != 0 {
                    r.read_u8()?;
                    r.read_u8()?;
                }
            }
        }

        // Pre-v45 UE1 declares DataSize=4 for Object/Class/Name properties but
        // writes a variable-length compact index on disk.
        if legacy_uobj && matches!(type_id, PROP_OBJECT | PROP_CLASS | PROP_NAME) {
            r.read_compact_index()?;
        } else if type_id != PROP_BOOL {
            r.skip(data_size as u64)?;
        }
    }
}

/// One UE1/UE2 script property, value bytes kept raw (`DataSize` bytes; a
/// bool's value lives in the tag itself).
#[derive(Debug, Clone, PartialEq)]
pub struct Ue12Property {
    pub name: String,
    /// `EPropType` id (`info & 0xF`).
    pub type_id: u8,
    /// Struct type for `StructProperty` (`Vector`, `Rotator`, ...).
    pub struct_name: Option<String>,
    pub array_index: u32,
    pub value: Vec<u8>,
    pub bool_value: bool,
    /// True for UC2 (v145+) where `ObjectProperty` payloads are `i32` instead
    /// of compact indices.
    pub int32_indices: bool,
}

impl Ue12Property {
    /// Native Color properties store BGRA bytes.
    pub(crate) fn as_color(&self) -> Option<[u8; 4]> {
        let b = self.value.get(..4)?;
        Some([b[2], b[1], b[0], b[3]])
    }

    pub fn as_f32(&self) -> Option<f32> {
        Some(f32::from_le_bytes(self.value.get(..4)?.try_into().ok()?))
    }

    pub fn as_i32(&self) -> Option<i32> {
        Some(i32::from_le_bytes(self.value.get(..4)?.try_into().ok()?))
    }

    pub fn as_u8(&self) -> Option<u8> {
        self.value.first().copied()
    }

    /// Three little-endian f32s (`Vector`, `Scale` heads, ...).
    pub fn as_vec3(&self) -> Option<[f32; 3]> {
        let f = |i: usize| -> Option<f32> {
            Some(f32::from_le_bytes(
                self.value.get(i * 4..i * 4 + 4)?.try_into().ok()?,
            ))
        };
        Some([f(0)?, f(1)?, f(2)?])
    }

    /// `Rotator`: pitch, yaw, roll as i32.
    pub fn as_rotator(&self) -> Option<[i32; 3]> {
        let f = |i: usize| -> Option<i32> {
            Some(i32::from_le_bytes(
                self.value.get(i * 4..i * 4 + 4)?.try_into().ok()?,
            ))
        };
        Some([f(0)?, f(1)?, f(2)?])
    }

    /// An object reference (`i32` for UC2 v145+, compact index otherwise) as an `ObjectRef`.
    pub fn as_object(&self) -> Option<ObjectRef> {
        if self.int32_indices {
            return self.as_i32().map(ObjectRef::from_raw);
        }
        let mut r = BinaryReader::new(&self.value);
        read_compact_index_raw(&mut r).ok().map(ObjectRef::from_raw)
    }
}

/// Read a UE1/UE2 property-tag list into [`Ue12Property`] values (same
/// encoding as [`skip_property_list`]).
pub fn read_property_list_ue12(r: &mut PkgReader<'_>, pkg: &Package) -> Result<Vec<Ue12Property>> {
    read_property_list_ue12_struct_arrays(r, pkg, &[])
}

pub(crate) fn is_ut2003_prerelease(pkg: &Package) -> bool {
    pkg.header.version < 120 && pkg.header.licensee_version == 25
}

fn tagged_structs(pkg: &Package) -> bool {
    pkg.header.generation == EngineGeneration::Ue2
        && pkg.header.version >= 118
        && !is_ut2003_prerelease(pkg)
        && !pkg.header.uses_int32_indices()
}

pub(crate) fn tagged_struct_arrays(pkg: &Package) -> bool {
    // UC1 Xbox stores array elements natively but standalone structs as tagged lists.
    tagged_structs(pkg) && !pkg.header.uses_uc1_names()
}

/// [`read_property_list_ue12`], but the `ArrayProperty`s named in
/// `struct_arrays` (arrays of tagged-list structs, e.g. StaticMesh
/// `Materials`) are read by walking their elements, as are UE2 struct values
/// (both only from v118 on, where structs other than Vector/Rotator/Color
/// are tagged lists; older saves, UT2003 pre-release v119/25, and UC1 Xbox
/// `v119/lic=28..=30` write struct array elements natively as `u8 flag +
/// CompactIndex` instead of tagged lists).
///
/// The engine never uses a known property's `DataSize`, and UE2 writes it
/// too small for containers of tagged lists: `FPropertyTag` counts the
/// container with `FArchiveCountSize`, whose nested tags map every object to
/// index 0, so an inner object ref that is really 3 bytes (`0x55 03 xx xx xx`)
/// is counted as 1 byte with no size byte - one byte short per such ref. Maps
/// with more than 8191 exports hit this (UT2004 v128/29 StaticMesh
/// `Materials`, TerrainInfo `Layers`). The walk is kept only when it is at
/// least `DataSize` long; otherwise `DataSize` is used as before.
pub fn read_property_list_ue12_struct_arrays(
    r: &mut PkgReader<'_>,
    pkg: &Package,
    struct_arrays: &[&str],
) -> Result<Vec<Ue12Property>> {
    read_properties(r, pkg, struct_arrays, 0)
}

fn read_properties(
    r: &mut PkgReader<'_>,
    pkg: &Package,
    struct_arrays: &[&str],
    depth: usize,
) -> Result<Vec<Ue12Property>> {
    let int32_indices = pkg.header.uses_int32_indices();
    let tagged_structs = tagged_structs(pkg);
    let tagged_struct_arrays = tagged_struct_arrays(pkg);
    let legacy_uobj = is_ue1_legacy_uobject(pkg);
    let post_none_pg = has_ue1_post_none_parent_group(pkg);
    let mut props = Vec::new();
    loop {
        let name = r.read_tag_name(pkg)?;
        if name.eq_ignore_ascii_case("none") {
            if post_none_pg {
                let _parent = r.read_compact_index()?;
                let _group = r.read_compact_index()?;
            }
            return Ok(props);
        }
        let info = r.read_u8()?;
        let type_id = info & 0x0F;
        let is_array = info & 0x80 != 0;
        let struct_name = if type_id == PROP_STRUCT {
            Some(read_fname_text(r, pkg)?)
        } else {
            None
        };
        let data_size: i32 = match (info >> 4) & 0x07 {
            0 => 1,
            1 => 2,
            2 => 4,
            3 => 12,
            4 => 16,
            5 => r.read_u8()? as i32,
            6 => r.read_u16()? as i32,
            7 => r.read_i32()?,
            _ => unreachable!(),
        };
        let mut array_index = 0u32;
        if type_id != PROP_BOOL && is_array {
            let b = r.read_u8()? as u32;
            array_index = if b < 128 {
                b
            } else if b & 0x40 == 0 {
                ((b & 0x7F) << 8) | r.read_u8()? as u32
            } else {
                let rest = [r.read_u8()?, r.read_u8()?, r.read_u8()?];
                ((b & 0x3F) << 24) | (rest[0] as u32) << 16 | (rest[1] as u32) << 8 | rest[2] as u32
            };
        }
        let tagged_struct = type_id == PROP_STRUCT
            && tagged_structs
            && !matches!(struct_name.as_deref(), Some("Vector" | "Rotator" | "Color"))
            // UC1 actor regions contain a compact Zone ref, a leaf index and a zone byte.
            && !(pkg.header.uses_uc1_names() && struct_name.as_deref() == Some("PointRegion"));
        let struct_array = type_id == PROP_ARRAY
            && tagged_struct_arrays
            && struct_arrays.iter().any(|n| n.eq_ignore_ascii_case(&name));
        let (value, bool_value) = if type_id == PROP_BOOL {
            (Vec::new(), is_array)
        } else if legacy_uobj && matches!(type_id, PROP_OBJECT | PROP_CLASS | PROP_NAME) {
            let start = r.pos();
            r.read_compact_index()?;
            let len = (r.pos() - start) as usize;
            r.seek(start)?;
            (r.read_bytes(len)?.to_vec(), false)
        } else {
            let size = ensure_count(data_size, "property size")?;
            let start = r.pos();
            // Fall back to DataSize before a deep chain can exhaust the stack.
            let walked = if depth < 32 && (tagged_struct || struct_array) {
                walk_tagged_value(r, pkg, struct_array, depth + 1).ok()
            } else {
                None
            };
            let len = walked
                .map(|end| (end - start) as usize)
                .filter(|&len| len >= size)
                .unwrap_or(size);
            r.seek(start)?;
            (r.read_bytes(len)?.to_vec(), false)
        };
        props.push(Ue12Property {
            name,
            type_id,
            struct_name,
            array_index,
            value,
            bool_value,
            int32_indices,
        });
    }
}

/// Walk one tagged-list struct value (or, for `array`, a count followed by
/// that many tagged lists) and return the end position.
fn walk_tagged_value(
    r: &mut PkgReader<'_>,
    pkg: &Package,
    array: bool,
    depth: usize,
) -> Result<u64> {
    let count = if array {
        ensure_count(r.read_compact_index()?, "struct array")?
    } else {
        1
    };
    for _ in 0..count {
        read_properties(r, pkg, &[], depth)?;
    }
    Ok(r.pos())
}

/// `RF_HasStack`: the export starts with an `FStateFrame` before its
/// properties (actors saved inside a state).
pub const RF_HAS_STACK: u64 = 0x0200_0000;

/// Skip the UE1/UE2 `FStateFrame` that precedes the properties of an export
/// with [`RF_HAS_STACK`] (UEViewer / SurrealEngine `UObject::Load`), or the
/// unconditional pre-v45 UE1 `UObject` prefix (`v < 40` 8-byte `UDatabase`
/// header + early `FStateFrame`).
pub fn skip_state_frame(r: &mut PkgReader<'_>, export: &ExportEntry) -> Result<()> {
    if has_ue1_unconditional_state_frame(r.pkg()) {
        if is_ue1_early_udatabase(r.pkg()) {
            let _num = r.read_i32()?;
            let _max = r.read_i32()?;
        }
        return skip_legacy_state_frame(r);
    }
    if export.flags & RF_HAS_STACK == 0 {
        return Ok(());
    }
    let node = r.read_compact_index()?;
    let _state_node = r.read_compact_index()?;
    let _probe_mask = (r.read_u32()?, r.read_u32()?); // QWORD
    let _latent_action = r.read_i32()?;
    if node != 0 {
        // UC2 stores the code offset as a 16-bit value.
        if r.pkg().header.uses_int32_indices() {
            r.read_u16()?;
        } else {
            let _offset = r.read_compact_index()?;
        }
    }
    Ok(())
}

/// Skip only the pre-v47 UE1 early `FStateFrame` (after any `< v40` 8-byte
/// `UDatabase` header has already been read).
pub fn skip_legacy_state_frame(r: &mut PkgReader<'_>) -> Result<()> {
    let state_node = r.read_compact_index()?;
    if state_node != 0 {
        let _offset = r.read_i32()?;
    }
    let _node = r.read_compact_index()?;
    let _probe_mask = (r.read_u32()?, r.read_u32()?); // QWORD
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::PackageHeader;

    #[test]
    fn animation_import_path_rejects_self_and_mutual_cycles() {
        let mut pkg = Package::parse(&crate::package::build_minimal_ue1_package()).unwrap();
        pkg.imports.push(pkg.imports[0].clone());
        pkg.imports[1].object_name = "Anim".into();
        pkg.imports[1].outer = ObjectRef::Import(0);
        assert_eq!(import_path(&pkg, 1).as_deref(), Some("Core.Anim"));
        for parent in [0, 1] {
            pkg.imports[0].outer = ObjectRef::Import(parent);
            assert_eq!(import_path(&pkg, 1), None);
        }
    }

    fn pkg(generation: EngineGeneration, version: i32) -> Package {
        Package {
            header: PackageHeader {
                tag: 0,
                generation,
                version,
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

    #[test]
    fn deeply_nested_struct_uses_declared_size() {
        let mut p = pkg(EngineGeneration::Ue2, 128);
        for name in ["None", "Nested"] {
            p.names.push(crate::package::NameTableEntry {
                name: name.into(),
                ..Default::default()
            });
        }
        let mut bytes = [1, 0x0a, 1].repeat(32);
        // At the limit use exactly three bytes, leaving the next None for the parent.
        bytes.extend([1, 0x5a, 1, 3, 1, 1, 42]);
        bytes.extend([0; 34]);
        let mut r = PkgReader::new(&bytes, &p);
        let props = read_property_list_ue12(&mut r, &p).unwrap();
        assert_eq!(props[0].value.len(), bytes.len() - 5);
        assert_eq!(r.remaining(), 1);
    }

    #[test]
    fn ue2_struct_values_are_walked_past_an_undersized_data_size() {
        // UE2 counts a container's DataSize with nested object refs mapped to
        // 0, so a 3-byte ref (`55 03 xx xx xx`) comes out one byte short.
        let mut p = pkg(EngineGeneration::Ue2, 128);
        p.names = [
            "None",
            "Materials",
            "Material",
            "Layers",
            "TerrainLayer",
            "After",
        ]
        .into_iter()
        .map(|s| crate::package::NameTableEntry {
            name: s.into(),
            ..Default::default()
        })
        .collect();
        let element = [2, 0x55, 3, 0x4B, 0xAC, 0x01, 0]; // Material=<3-byte ref>, None
        let mut bytes = vec![1, 0x59, 7, 1]; // Materials: array, DataSize 7 (real 8), count 1
        bytes.extend_from_slice(&element);
        bytes.extend_from_slice(&[3, 0x5A, 4, 6]); // Layers: TerrainLayer struct, DataSize 6 (real 7)
        bytes.extend_from_slice(&element);
        bytes.extend_from_slice(&[5, 0x22, 9, 0, 0, 0, 0]); // After = 9, None
        let props = read_property_list_ue12_struct_arrays(
            &mut PkgReader::new(&bytes, &p),
            &p,
            &["Materials"],
        )
        .unwrap();
        let names: Vec<_> = props.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Materials", "Layers", "After"]);
        assert_eq!((props[0].value.len(), props[1].value.len()), (8, 7));
        assert_eq!(props[2].as_i32(), Some(9));

        // Before v120 (including v115 and UT2003 927 v119) structs are binary: DataSize is used as written.
        let mut old = p.clone();
        old.header.version = 115;
        let bytes = [3, 0x5A, 4, 2, 0xAA, 0xBB, 5, 0x22, 9, 0, 0, 0, 0];
        let props = read_property_list_ue12(&mut PkgReader::new(&bytes, &old), &old).unwrap();
        assert_eq!((props[0].value.len(), props[1].as_i32()), (2, Some(9)));

        // Binary FStaticMeshMaterial at UT2003 927 (v119/25) must not be walked,
        // while UC1 (v119/28) and standard v118+ keep tagged structs enabled.
        let mut v119 = p.clone();
        v119.header.version = 119;
        v119.header.licensee_version = 25;
        let bytes_119 = [1, 0x59, 3, 1, 1, 0x91, 5, 0x22, 9, 0, 0, 0, 0];
        let props_119 = read_property_list_ue12_struct_arrays(
            &mut PkgReader::new(&bytes_119, &v119),
            &v119,
            &["Materials"],
        )
        .unwrap();
        assert_eq!(
            (props_119[0].value.len(), props_119[1].as_i32()),
            (3, Some(9))
        );
    }

    #[test]
    fn array_count_is_compact_for_ue1_ue2_and_i32_for_ue3() {
        let ue1 = pkg(EngineGeneration::Ue1, 63);
        let bytes = [0x05];
        let mut r = PkgReader::new(&bytes, &ue1);
        assert_eq!(r.read_array_count().unwrap(), 5);

        let ue2 = pkg(EngineGeneration::Ue2, 126);
        let bytes = [0x09];
        let mut r = PkgReader::new(&bytes, &ue2);
        assert_eq!(r.read_array_count().unwrap(), 9);

        let ue3 = pkg(EngineGeneration::Ue3, 500);
        let bytes = [5u8, 0, 0, 0];
        let mut r = PkgReader::new(&bytes, &ue3);
        assert_eq!(r.read_array_count().unwrap(), 5);
    }

    #[test]
    fn fname_index_gains_extra_field_at_version_343() {
        // UE1/UE2: compact index, no extra index.
        let ue2 = pkg(EngineGeneration::Ue2, 126);
        let bytes = [3u8];
        let mut r = PkgReader::new(&bytes, &ue2);
        assert_eq!(r.read_fname_index().unwrap(), [3, 0]);

        // UE3 before 343: int32 index, no extra index.
        let ue3 = pkg(EngineGeneration::Ue3, 342);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&3i32.to_le_bytes());
        let mut r = PkgReader::new(&bytes, &ue3);
        assert_eq!(r.read_fname_index().unwrap(), [3, 0]);

        // UE3 at/after 343: int32 index + int32 extra index.
        let ue3 = pkg(EngineGeneration::Ue3, 343);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&3i32.to_le_bytes());
        bytes.extend_from_slice(&2i32.to_le_bytes());
        let mut r = PkgReader::new(&bytes, &ue3);
        assert_eq!(r.read_fname_index().unwrap(), [3, 2]);
    }

    #[test]
    fn lazy_count_reads_skip_position_only_after_version_61() {
        let ue1_v61 = pkg(EngineGeneration::Ue1, 61);
        let bytes = [7u8];
        let mut r = PkgReader::new(&bytes, &ue1_v61);
        assert_eq!(read_lazy_count(&mut r).unwrap(), 7);

        let ue1_v62 = pkg(EngineGeneration::Ue1, 62);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&99i32.to_le_bytes());
        bytes.push(7);
        let mut r = PkgReader::new(&bytes, &ue1_v62);
        assert_eq!(read_lazy_count(&mut r).unwrap(), 7);
    }

    #[test]
    fn seek_and_skip_error_past_buffer_end() {
        let ue1 = pkg(EngineGeneration::Ue1, 63);
        let bytes = [0u8; 4];
        let mut r = PkgReader::new(&bytes, &ue1);
        assert!(r.seek(5).is_err());
        assert!(r.skip(5).is_err());
        assert!(r.seek(4).is_ok());
        assert_eq!(r.pos(), 4);
    }

    #[test]
    fn as_object_respects_int32_indices_flag() {
        // UC2 (v145+) stores object refs as little-endian i32 (imports < 0, exports >= 64).
        let prop_i32 = Ue12Property {
            name: "Material".into(),
            type_id: 5,
            struct_name: None,
            array_index: 0,
            value: (-12i32).to_le_bytes().to_vec(),
            bool_value: false,
            int32_indices: true,
        };
        assert_eq!(prop_i32.as_object(), Some(ObjectRef::from_raw(-12)));

        let prop_big = Ue12Property {
            value: 300i32.to_le_bytes().to_vec(),
            ..prop_i32.clone()
        };
        assert_eq!(prop_big.as_object(), Some(ObjectRef::from_raw(300)));

        // Standard UE1/UE2 uses compact indices (single byte 0x85 = -5).
        let prop_compact = Ue12Property {
            value: vec![0x80 | 0x05], // negative sign bit + value 5 => -5
            int32_indices: false,
            ..prop_i32
        };
        assert_eq!(prop_compact.as_object(), Some(ObjectRef::from_raw(-5)));
    }

    #[test]
    fn fsphere_reads_radius_only_above_version_61() {
        let mut bytes = Vec::new();
        for f in [1.0f32, 2.0, 3.0, 9.0] {
            bytes.extend_from_slice(&f.to_le_bytes());
        }
        let ue1_61 = pkg(EngineGeneration::Ue1, 61);
        let mut r61 = PkgReader::new(&bytes, &ue1_61);
        let s61 = read_fsphere(&mut r61).unwrap();
        assert_eq!(r61.pos(), 12);
        assert_eq!(s61.radius, 0.0);

        let ue1_62 = pkg(EngineGeneration::Ue1, 62);
        let mut r62 = PkgReader::new(&bytes, &ue1_62);
        let s62 = read_fsphere(&mut r62).unwrap();
        assert_eq!(r62.pos(), 16);
        assert_eq!(s62.radius, 9.0);

        let ue1_40 = pkg(EngineGeneration::Ue1, 40);
        let mut r40 = PkgReader::new(&bytes, &ue1_40);
        let s40 = read_fsphere(&mut r40).unwrap();
        assert_eq!(r40.pos(), 16);
        assert_eq!(s40.radius, 9.0);

        let ue1_42 = pkg(EngineGeneration::Ue1, 42);
        let mut r42 = PkgReader::new(&bytes, &ue1_42);
        let s42 = read_fsphere(&mut r42).unwrap();
        assert_eq!(r42.pos(), 12);
        assert_eq!(s42.radius, 0.0);
    }

    #[test]
    fn ue1_legacy_uobject_prefix_and_compact_object_prop() {
        let mut p35 = pkg(EngineGeneration::Ue1, 35);
        p35.names = ["None", "Palette", "Mask"]
            .into_iter()
            .map(|s| crate::package::NameTableEntry {
                name: s.into(),
                ..Default::default()
            })
            .collect();
        let exp = ExportEntry {
            class: ObjectRef::Null,
            super_field: ObjectRef::Null,
            archetype: ObjectRef::Null,
            outer: ObjectRef::Null,
            object_name: "Tex0".into(),
            flags: 0x000F_0004,
            serial_size: 0,
            serial_offset: 0,
        };
        // v35: 8B UDatabase(0,0), state_node=-1 + offset=0, node=0, probe_mask=u64::MAX
        // then Palette(1) type=5 DataSize=4(tag) ci=17, None(0), Parent=0, Group=2(Mask), tail=0xAB
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0i32.to_le_bytes());
        bytes.extend_from_slice(&0i32.to_le_bytes());
        bytes.push(0x81); // state_node = -1
        bytes.extend_from_slice(&0i32.to_le_bytes());
        bytes.push(0x00); // node = 0
        bytes.extend_from_slice(&u64::MAX.to_le_bytes());
        bytes.extend_from_slice(&[1, 0x25, 17, 0, 0, 2, 0xAB]);

        let mut r = PkgReader::new(&bytes, &p35);
        skip_state_frame(&mut r, &exp).unwrap();
        let props = read_property_list_ue12(&mut r, &p35).unwrap();
        assert_eq!(props.len(), 1);
        assert_eq!(props[0].name, "Palette");
        assert_eq!(props[0].as_object(), Some(ObjectRef::from_raw(17)));
        assert_eq!(r.read_u8().unwrap(), 0xAB);
    }

    #[test]
    fn ue1_v55_skips_post_none_parent_and_group() {
        let mut p55 = pkg(EngineGeneration::Ue1, 55);
        p55.names = ["None"]
            .into_iter()
            .map(|s| crate::package::NameTableEntry {
                name: s.into(),
                ..Default::default()
            })
            .collect();
        // v55/0 writes None(0) followed by Parent(0) and Group(0) compact indices.
        let bytes = [0u8, 0u8, 0u8, 0xCCu8];
        let mut r = PkgReader::new(&bytes, &p55);
        skip_property_list(&mut r, &p55).unwrap();
        assert_eq!(r.read_u8().unwrap(), 0xCC);
    }

    #[test]
    fn uc1_keeps_tagged_walk_for_standalone_structs_while_skipping_struct_arrays() {
        let mut uc1 = pkg(EngineGeneration::Ue2, 119);
        uc1.header.licensee_version = 30;
        uc1.names = ["None", "CustomBox", "CustomStruct", "InnerRef"]
            .into_iter()
            .map(|s| crate::package::NameTableEntry {
                name: s.into(),
                ..Default::default()
            })
            .collect();
        // CustomBox (name=1), StructProperty (info = 0x5A: size_type=5, Struct=10),
        // struct_name = CustomStruct (2), bogus DataSize = 1 (UE2 short count),
        // tagged list: InnerRef(3), IntProperty(info=0x22: size=4, int=2), [42, 0, 0, 0],
        // inner None(0), outer None(0), sentinel 0xDD.
        let bytes = [
            1u8,  // name = CustomBox
            0x5A, // array=0, size_type=5 (u8), type=PROP_STRUCT(10)
            2u8,  // struct_name = CustomStruct
            1u8,  // bogus DataSize = 1 (smaller than actual 7-byte tagged inner list)
            3u8,  // inner name = InnerRef
            0x22, // size_type=2 (4B), PROP_INT(2)
            42u8, 0u8, 0u8, 0u8, // int32 = 42
            0u8, // inner None
            0u8, // outer None
            0xDD,
        ];
        let mut r = PkgReader::new(&bytes, &uc1);
        let props = read_property_list_ue12_struct_arrays(&mut r, &uc1, &["Materials"]).unwrap();
        assert_eq!(props.len(), 1);
        assert_eq!(r.read_u8().unwrap(), 0xDD);
    }
}
