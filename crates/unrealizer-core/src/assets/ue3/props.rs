//! UE3 script property (`FPropertyTag`) reading.
//!
//! UE3 objects serialize their UnrealScript-defined fields as a self-describing
//! property-tag list *before* any native fields (UEViewer `UObject::Serialize`).
//! This module reads tags and either skips or materializes their values. Field
//! order follows the UE3 `FPropertyTag` layout:
//!
//! ```text
//! Name        FName   (index int32, + int32 extra index for ArVer >= 343)
//! Type        FName   ("IntProperty", "BoolProperty", "ArrayProperty", ...)
//! Size        int32   (serialized size of the value, or element size for arrays)
//! ArrayIndex  int32   (bool properties store their value here)
//! StructName  FName   (StructProperty only)
//! ```
//!
//! A `BoolProperty` stores its value in `ArrayIndex` and has no payload. Every
//! other property with `ArrayIndex == 0` is followed by `Size` payload bytes.
//! A dynamic array (`ArrayProperty`) is an `int32` element count followed by the
//! elements (`count * Size` bytes, which also works for struct arrays because
//! each element serializes to exactly `Size` bytes).

use crate::assets::common::{read_fname_text, PkgReader};
use crate::error::{ParseError, Result};
use crate::package::Package;

/// A parsed property tag (without its payload).
#[derive(Debug, Clone)]
pub struct PropTag {
    pub name: String,
    pub type_name: String,
    pub size: i32,
    pub array_index: i32,
    /// Struct type name (StructProperty only). Informational; struct payloads
    /// are skipped by byte size.
    #[allow(dead_code)]
    pub struct_name: Option<String>,
}

impl PropTag {
    pub fn is_type(&self, t: &str) -> bool {
        self.type_name.eq_ignore_ascii_case(t)
    }
}

/// Read the next property tag, or `None` at the "None" terminator.
pub fn read_tag(r: &mut PkgReader<'_>, pkg: &Package) -> Result<Option<PropTag>> {
    let name = read_fname_text(r, pkg)?;
    if name.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let type_name = read_fname_text(r, pkg)?;
    let size = r.read_i32()?;
    let array_index = r.read_i32()?;
    let struct_name = if type_name.eq_ignore_ascii_case("StructProperty") {
        Some(read_fname_text(r, pkg)?)
    } else {
        None
    };
    Ok(Some(PropTag {
        name,
        type_name,
        size,
        array_index,
        struct_name,
    }))
}

/// Read and discard the value for a tag, leaving the reader after it.
pub fn skip_value(r: &mut PkgReader<'_>, tag: &PropTag) -> Result<()> {
    if tag.is_type("BoolProperty") {
        // Value lives in ArrayIndex; no payload bytes.
        return Ok(());
    }
    if tag.is_type("ArrayProperty") {
        let count = r.read_i32()?;
        let bytes = (count as i64)
            .checked_mul(tag.size as i64)
            .ok_or_else(|| ParseError::InvalidData {
                offset: r.pos(),
                message: "property array size overflow".to_string(),
            })?;
        if bytes < 0 || bytes > 1 << 30 {
            return Err(ParseError::InvalidData {
                offset: r.pos(),
                message: format!("implausible property array payload {bytes} bytes"),
            });
        }
        r.skip(bytes as u64)?;
        return Ok(());
    }
    // Scalar or struct: payload is present only for the non-array element.
    if tag.array_index == 0 {
        r.skip(tag.size.max(0) as u64)?;
    }
    Ok(())
}

/// Read a `NameProperty` value as text.
pub fn read_fname_value(r: &mut PkgReader<'_>, pkg: &Package, tag: &PropTag) -> Result<String> {
    if !tag.is_type("NameProperty") {
        return Err(bad_type(tag, "NameProperty"));
    }
    let text = read_fname_text(r, pkg)?;
    Ok(text)
}

/// Read a `FloatProperty` value.
pub fn read_f32_value(r: &mut PkgReader<'_>, tag: &PropTag) -> Result<f32> {
    if !tag.is_type("FloatProperty") {
        return Err(bad_type(tag, "FloatProperty"));
    }
    Ok(r.read_f32()?)
}

/// Read an `IntProperty` value.
pub fn read_i32_value(r: &mut PkgReader<'_>, tag: &PropTag) -> Result<i32> {
    if !tag.is_type("IntProperty") {
        return Err(bad_type(tag, "IntProperty"));
    }
    Ok(r.read_i32()?)
}

/// A `BoolProperty` value is stored in the tag itself.
pub fn read_bool_value(tag: &PropTag) -> Result<bool> {
    if !tag.is_type("BoolProperty") {
        return Err(bad_type(tag, "BoolProperty"));
    }
    Ok(tag.array_index != 0)
}

/// Read a `ByteProperty` enum. Uncooked packages store an `FName` (Size == 8);
/// cooked packages store a one-byte enum index (Size == 1). Returns either the
/// enum entry name or the decimal index as a string.
pub fn read_enum_value(r: &mut PkgReader<'_>, pkg: &Package, tag: &PropTag) -> Result<String> {
    if !tag.is_type("ByteProperty") {
        return Err(bad_type(tag, "ByteProperty"));
    }
    if tag.size == 8 {
        read_fname_text(r, pkg)
    } else if tag.size == 1 {
        Ok(r.read_u8()?.to_string())
    } else {
        Err(ParseError::InvalidData {
            offset: r.pos(),
            message: format!(
                "unexpected ByteProperty size {} for property {}",
                tag.size, tag.name
            ),
        })
    }
}

/// Read a `TArray<FName>` property.
pub fn read_fname_array(r: &mut PkgReader<'_>, pkg: &Package, tag: &PropTag) -> Result<Vec<String>> {
    if !tag.is_type("ArrayProperty") {
        return Err(bad_type(tag, "ArrayProperty"));
    }
    let count = r.read_i32()?;
    let count = ensure_count(count)?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(read_fname_text(r, pkg)?);
    }
    Ok(out)
}

/// Read a `TArray<int>` property.
pub fn read_i32_array(r: &mut PkgReader<'_>, tag: &PropTag) -> Result<Vec<i32>> {
    if !tag.is_type("ArrayProperty") {
        return Err(bad_type(tag, "ArrayProperty"));
    }
    let count = r.read_i32()?;
    let count = ensure_count(count)?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(r.read_i32()?);
    }
    Ok(out)
}

/// Read a `TArray<UObject*>` property (package indices).
pub fn read_obj_array(r: &mut PkgReader<'_>, tag: &PropTag) -> Result<Vec<i32>> {
    if !tag.is_type("ArrayProperty") {
        return Err(bad_type(tag, "ArrayProperty"));
    }
    let count = r.read_i32()?;
    let count = ensure_count(count)?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(r.read_i32()?);
    }
    Ok(out)
}

/// Read a `TArray<byte>` (raw byte array, e.g. `CompressedByteStream`).
pub fn read_u8_array(r: &mut PkgReader<'_>) -> Result<Vec<u8>> {
    let count = r.read_i32()?;
    let count = ensure_count(count)?;
    Ok(r.read_bytes(count)?.to_vec())
}

fn ensure_count(count: i32) -> Result<usize> {
    if count < 0 || count > 100_000_000 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("implausible property array count {count}"),
        });
    }
    Ok(count as usize)
}

fn bad_type(tag: &PropTag, expected: &str) -> ParseError {
    ParseError::InvalidData {
        offset: 0,
        message: format!(
            "property {} has type {}, expected {expected}",
            tag.name, tag.type_name
        ),
    }
}
