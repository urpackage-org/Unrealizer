// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE4/UE5 object properties, both on-disk forms:
//!
//! - **Tagged** (editor saves, most UE4 games): every property carries its
//!   name, type and size, so unknown ones can be skipped. UE5.4+ replaced
//!   the type fields with a type-name tree and a flags byte.
//! - **Unversioned** (cooked UE5 and late UE4 games): a bit header says
//!   which schema slots are present; types come from a `.usmap`.
//!
//! Both decode into [`Props`] through one value reader
//! (CUE4Parse `FPropertyTag.cs`, `FPropertyTagType.cs`, `FScriptStruct.cs`,
//! `FUnversionedHeader.cs`).

use super::usmap::{default_mappings, PropType, Usmap};
use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};
use crate::package::primitives::read_fstring_fixed;
use crate::package::ue_version::{ue, UeVersion};
use crate::package::Package;
use std::sync::Arc;

const VER_UE4_ARRAY_PROPERTY_INNER_TAGS: i32 = 282;
const VER_UE4_STRUCT_GUID_IN_PROPERTY_TAG: i32 = 441;
const VER_UE4_INNER_ARRAY_TAG_INFO: i32 = 500;
const VER_UE4_PROPERTY_GUID_IN_PROPERTY_TAG: i32 = 503;
const VER_UE4_PROPERTY_TAG_SET_MAP_SUPPORT: i32 = 509;
const VER_UE5_LARGE_WORLD_COORDINATES: i32 = 1004;
const VER_UE5_FSOFTOBJECTPATH_REMOVE_ASSET_PATH_FNAMES: i32 = 1007;
const VER_UE5_PROPERTY_TAG_EXTENSION: i32 = 1011;
const VER_UE5_PROPERTY_TAG_COMPLETE_TYPE_NAME: i32 = 1012;
const PKG_UNVERSIONED_PROPERTIES: u32 = 0x2000;
const PKG_FILTER_EDITOR_ONLY: u32 = 0x8000_0000;
const MAX_ITEMS: usize = 1 << 24;
const MAX_BYTE_ARRAY: usize = 512 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum Prop {
    Bool(bool),
    Int(i64),
    Float(f64),
    Name(String),
    Str(String),
    /// Package index: >0 export, <0 import, 0 null.
    Object(i32),
    Soft(String),
    Struct(String, Props),
    /// A native (binary) struct, as numbers where that makes sense.
    Native(String, Vec<f64>),
    Array(Vec<Prop>),
    /// Packed raw byte array (`ArrayProperty` of `ByteProperty`).
    ByteArray(Vec<u8>),
    Map(Vec<(Prop, Prop)>),
    /// Present but not decoded (skipped by size).
    Opaque,
}

impl Prop {
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Prop::Int(v) => Some(*v),
            Prop::Bool(b) => Some(*b as i64),
            Prop::Float(f) => Some(*f as i64),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Prop::Float(v) => Some(*v),
            Prop::Int(v) => Some(*v as f64),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Prop::Name(s) | Prop::Str(s) | Prop::Soft(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_object(&self) -> Option<i32> {
        match self {
            Prop::Object(i) => Some(*i),
            _ => None,
        }
    }
    pub fn as_struct(&self) -> Option<&Props> {
        match self {
            Prop::Struct(_, p) => Some(p),
            _ => None,
        }
    }
    pub fn as_array(&self) -> &[Prop] {
        match self {
            Prop::Array(v) => v,
            _ => &[],
        }
    }
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Prop::ByteArray(b) => Some(b),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Props(pub Vec<(String, Prop)>);

impl Props {
    pub fn get(&self, name: &str) -> Option<&Prop> {
        self.0.iter().find(|(n, _)| n == name).map(|(_, p)| p)
    }
    pub fn get_all(&self, name: &str) -> impl Iterator<Item = &Prop> {
        let name = name.to_string();
        self.0
            .iter()
            .filter(move |(n, _)| *n == name)
            .map(|(_, p)| p)
    }
}

/// Everything version-dependent a UE4/5 reader needs for one package.
#[derive(Clone)]
pub struct Ctx<'a> {
    pub pkg: &'a Package,
    pub ver: UeVersion,
    pub ue4: i32,
    pub ue5: i32,
    pub unversioned_props: bool,
    pub mappings: Option<Arc<Usmap>>,
}

impl<'a> Ctx<'a> {
    pub fn new(pkg: &'a Package) -> Result<Self> {
        let unversioned_props = pkg.header.package_flags & PKG_UNVERSIONED_PROPERTIES != 0;
        let mappings = if unversioned_props {
            match default_mappings() {
                Some(m) => Some(m?),
                None => None,
            }
        } else {
            None
        };
        Ok(Self {
            pkg,
            ver: pkg.header.ue_version(),
            ue4: pkg.header.file_version_ue4,
            ue5: pkg.header.file_version_ue5,
            unversioned_props,
            mappings,
        })
    }

    /// Uncooked (editor) package: editor-only data is still serialized.
    pub fn editor_data(&self) -> bool {
        self.pkg.header.package_flags & PKG_FILTER_EDITOR_ONLY == 0
    }

    pub fn lwc(&self) -> bool {
        self.ue5 >= VER_UE5_LARGE_WORLD_COORDINATES
    }

    pub fn at_least(&self, major: u8, minor: u8) -> bool {
        self.ver >= ue(major, minor)
    }

    pub fn custom_version(&self, a: u32, b: u32, c: u32, d: u32) -> Option<i32> {
        self.pkg
            .header
            .custom_versions
            .iter()
            .find(|cv| cv.key.a == a && cv.key.b == b && cv.key.c == c && cv.key.d == d)
            .map(|cv| cv.version)
    }

    pub fn name(&self, r: &mut BinaryReader) -> Result<String> {
        let at = r.position();
        let index = r.read_i32()?;
        let number = r.read_i32()?;
        let base = self
            .pkg
            .names
            .get(index.max(0) as usize)
            .filter(|_| index >= 0)
            .map(|n| n.name.as_str())
            .ok_or(ParseError::IndexOutOfRange {
                offset: at,
                index: index as i64,
                len: self.pkg.names.len(),
            })?;
        Ok(if number > 0 {
            format!("{base}_{}", number - 1)
        } else {
            base.to_string()
        })
    }

    /// `FVector` (doubles from UE5.0 large world coordinates).
    pub fn vector(&self, r: &mut BinaryReader) -> Result<[f64; 3]> {
        Ok([self.real(r)?, self.real(r)?, self.real(r)?])
    }

    pub fn real(&self, r: &mut BinaryReader) -> Result<f64> {
        if self.lwc() {
            r.read_f64()
        } else {
            Ok(r.read_f32()? as f64)
        }
    }

    /// Reads an object's properties starting at the reader's position.
    pub fn read_object_props(&self, r: &mut BinaryReader, class: &str) -> Result<Props> {
        if self.unversioned_props {
            let m = self.mappings.clone().ok_or_else(|| {
                ParseError::Unsupported(
                    "this cooked package stores unversioned properties: pass the game's \
                     mappings with --usmap <file.usmap> (dump one with UE4SS or Dumper-7)"
                        .into(),
                )
            })?;
            read_unversioned(r, self, &m, class)
        } else {
            read_tagged(r, self)
        }
    }
}

fn simple(n: &str) -> PropType {
    PropType::Simple(n.to_string())
}

// ---------------------------------------------------------------- tagged

const MAX_DEPTH: usize = 64;

fn check_depth(r: &BinaryReader, depth: usize, what: &str) -> Result<()> {
    if depth >= MAX_DEPTH {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("{what} nesting exceeds limit ({MAX_DEPTH})"),
        });
    }
    Ok(())
}

struct TypeNode {
    name: String,
    inner: Vec<TypeNode>,
}

fn read_type_tree(r: &mut BinaryReader, ctx: &Ctx, depth: usize) -> Result<TypeNode> {
    check_depth(r, depth, "property type tree")?;
    let name = ctx.name(r)?;
    let n = r.read_i32()?;
    if !(0..=16).contains(&n) {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("property type `{name}` has {n} inner types"),
        });
    }
    let mut inner = Vec::new();
    for _ in 0..n {
        inner.push(read_type_tree(r, ctx, depth + 1)?);
    }
    Ok(TypeNode { name, inner })
}

fn node_to_type(n: &TypeNode) -> PropType {
    let first = |i: usize| {
        n.inner
            .get(i)
            .map(node_to_type)
            .unwrap_or_else(|| simple("None"))
    };
    match n.name.as_str() {
        "StructProperty" => {
            PropType::Struct(n.inner.first().map(|x| x.name.clone()).unwrap_or_default())
        }
        "ArrayProperty" => PropType::Array(Box::new(first(0))),
        "SetProperty" => PropType::Set(Box::new(first(0))),
        "OptionalProperty" => PropType::Optional(Box::new(first(0))),
        "MapProperty" => PropType::Map(Box::new(first(0)), Box::new(first(1))),
        "EnumProperty" => PropType::Enum {
            name: n.inner.first().map(|x| x.name.clone()).unwrap_or_default(),
            inner: Box::new(
                n.inner
                    .get(1)
                    .map(node_to_type)
                    .unwrap_or_else(|| simple("ByteProperty")),
            ),
        },
        "ByteProperty" if !n.inner.is_empty() => PropType::Enum {
            name: n.inner[0].name.clone(),
            inner: Box::new(simple("ByteProperty")),
        },
        other => simple(other),
    }
}

pub fn read_tagged(r: &mut BinaryReader, ctx: &Ctx) -> Result<Props> {
    read_tagged_at(r, ctx, 0)
}

fn read_tagged_at(r: &mut BinaryReader, ctx: &Ctx, depth: usize) -> Result<Props> {
    check_depth(r, depth, "tagged property")?;
    let mut props = Props::default();
    for _ in 0..100_000 {
        let name = ctx.name(r)?;
        if name == "None" {
            return Ok(props);
        }
        let ty;
        let size;
        let mut bool_value = false;
        if ctx.ue5 >= VER_UE5_PROPERTY_TAG_COMPLETE_TYPE_NAME {
            ty = node_to_type(&read_type_tree(r, ctx, depth)?);
            size = r.read_i32()?;
            let flags = r.read_u8()?;
            if flags & 0x01 != 0 {
                r.read_i32()?; // array index
            }
            if flags & 0x02 != 0 {
                r.skip(16)?;
            }
            if flags & 0x04 != 0 {
                let ext = r.read_u8()?;
                if ext & 0x02 != 0 {
                    r.skip(2)?; // override operation, experimental flag
                }
            }
            bool_value = flags & 0x10 != 0;
        } else {
            let t = ctx.name(r)?;
            size = r.read_i32()?;
            r.read_i32()?; // array index
            ty = match t.as_str() {
                "StructProperty" => {
                    let s = ctx.name(r)?;
                    if ctx.ue4 >= VER_UE4_STRUCT_GUID_IN_PROPERTY_TAG {
                        r.skip(16)?;
                    }
                    PropType::Struct(s)
                }
                "BoolProperty" => {
                    bool_value = r.read_u8()? != 0;
                    simple("BoolProperty")
                }
                "ByteProperty" => {
                    ctx.name(r)?;
                    simple("ByteProperty")
                }
                "EnumProperty" => PropType::Enum {
                    name: ctx.name(r)?,
                    inner: Box::new(simple("NameProperty")),
                },
                "ArrayProperty" => {
                    let inner = if ctx.ue4 >= VER_UE4_ARRAY_PROPERTY_INNER_TAGS {
                        ctx.name(r)?
                    } else {
                        String::new()
                    };
                    PropType::Array(Box::new(simple(&inner)))
                }
                "SetProperty" => {
                    let inner = if ctx.ue4 >= VER_UE4_PROPERTY_TAG_SET_MAP_SUPPORT {
                        ctx.name(r)?
                    } else {
                        String::new()
                    };
                    PropType::Set(Box::new(simple(&inner)))
                }
                "OptionalProperty" => PropType::Optional(Box::new(simple(&ctx.name(r)?))),
                "MapProperty" => {
                    if ctx.ue4 >= VER_UE4_PROPERTY_TAG_SET_MAP_SUPPORT {
                        let k = ctx.name(r)?;
                        let v = ctx.name(r)?;
                        PropType::Map(Box::new(simple(&k)), Box::new(simple(&v)))
                    } else {
                        simple("MapProperty")
                    }
                }
                other => simple(other),
            };
            if ctx.ue4 >= VER_UE4_PROPERTY_GUID_IN_PROPERTY_TAG && r.read_u8()? != 0 {
                r.skip(16)?; // property guid
            }
            if ctx.ue5 >= VER_UE5_PROPERTY_TAG_EXTENSION {
                let ext = r.read_u8()?;
                if ext & 0x02 != 0 {
                    r.skip(2)?;
                }
            }
        }
        if size < 0 || size as usize > r.remaining() {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!("property `{name}` claims {size} bytes"),
            });
        }
        let start = r.position();
        let value = if matches!(&ty, PropType::Simple(s) if s == "BoolProperty") {
            Prop::Bool(bool_value)
        } else {
            let bytes = r.read_bytes(size as usize)?;
            let mut sub = BinaryReader::new(bytes);
            read_value(&mut sub, ctx, &ty, Mode::Tagged(size as usize), depth + 1).unwrap_or_else(
                |_| match name.as_str() {
                    // Animation curve ids follow the properties, one per
                    // curve: the count must survive unread curves.
                    "FloatCurves" => unread_array(&ty, bytes),
                    _ => Prop::Opaque,
                },
            )
        };
        r.seek(start + size as u64);
        props.0.push((name, value));
    }
    Err(ParseError::InvalidData {
        offset: r.position(),
        message: "property list never ends".into(),
    })
}

// ----------------------------------------------------------- unversioned

pub fn read_unversioned(r: &mut BinaryReader, ctx: &Ctx, m: &Usmap, class: &str) -> Result<Props> {
    read_unversioned_at(r, ctx, m, class, 0)
}

fn read_unversioned_at(
    r: &mut BinaryReader,
    ctx: &Ctx,
    m: &Usmap,
    class: &str,
    depth: usize,
) -> Result<Props> {
    check_depth(r, depth, "unversioned property")?;
    if m.chain(class).is_empty() {
        return Err(ParseError::Unsupported(format!(
            "the .usmap has no layout for `{class}` (wrong mappings for this game?)"
        )));
    }
    // Fragments: skip count (7 bits), has-zeroes (bit 7), last (bit 8),
    // value count (bits 9-15).
    let mut frags = Vec::new();
    let (mut zero_bits, mut total) = (0usize, 0usize);
    loop {
        let f = r.read_u16()?;
        let skip = (f & 0x7F) as usize;
        let zeroes = f & 0x80 != 0;
        let last = f & 0x100 != 0;
        let n = (f >> 9) as usize;
        if zeroes {
            zero_bits += n;
        }
        total += skip + n;
        frags.push((skip, zeroes, n));
        if last {
            break;
        }
        if frags.len() > 4096 {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: "unversioned property header exceeds fragment limit".into(),
            });
        }
    }
    let mask: Vec<bool> = if zero_bits == 0 {
        Vec::new()
    } else {
        let bytes = if zero_bits <= 8 {
            1
        } else if zero_bits <= 16 {
            2
        } else {
            zero_bits.div_ceil(32) * 4
        };
        let raw = r.read_bytes(bytes)?;
        (0..zero_bits)
            .map(|i| raw[i / 8] >> (i % 8) & 1 != 0)
            .collect()
    };
    let mut props = Props::default();
    let (mut index, mut zi) = (0usize, 0usize);
    let _ = total;
    for (skip, zeroes, n) in frags {
        index += skip;
        for _ in 0..n {
            let info = m.property_at(class, index).ok_or_else(|| {
                ParseError::Unsupported(format!(
                    "the .usmap has no property #{index} for `{class}` (mappings from another game version?)"
                ))
            })?;
            let is_zero = zeroes && {
                let z = mask.get(zi).copied().unwrap_or(false);
                zi += 1;
                z
            };
            let value = if is_zero {
                zero_value(&info.ty)
            } else {
                read_value(r, ctx, &info.ty, Mode::Unversioned, depth + 1).map_err(|e| {
                    ParseError::InvalidData {
                        offset: r.position(),
                        message: format!("{class}.{}: {e}", info.name),
                    }
                })?
            };
            props.0.push((info.name.clone(), value));
            index += 1;
        }
    }
    Ok(props)
}

fn zero_value(ty: &PropType) -> Prop {
    match ty {
        PropType::Simple(s) => match s.as_str() {
            "BoolProperty" => Prop::Bool(false),
            "FloatProperty" | "DoubleProperty" => Prop::Float(0.0),
            "NameProperty" => Prop::Name("None".into()),
            "StrProperty" => Prop::Str(String::new()),
            "ObjectProperty" | "ClassProperty" => Prop::Object(0),
            _ => Prop::Int(0),
        },
        PropType::Array(inner) => match &**inner {
            PropType::Simple(t) if t == "ByteProperty" => Prop::ByteArray(Vec::new()),
            _ => Prop::Array(Vec::new()),
        },
        PropType::Set(_) => Prop::Array(Vec::new()),
        PropType::Map(..) => Prop::Map(Vec::new()),
        PropType::Struct(s) => {
            let count = match native(s) {
                Some(Native::Reals(n) | Native::F32(n) | Native::I32(n)) => n,
                Some(Native::BoxReal(n)) => n * 2,
                Some(Native::Bytes(n)) if s == "Color" => n,
                _ => return Prop::Struct(s.clone(), Props::default()),
            };
            Prop::Native(s.clone(), vec![0.0; count])
        }
        _ => Prop::Int(0),
    }
}

// ------------------------------------------------------------------ values

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Top-level tagged value with its size.
    Tagged(usize),
    /// Inside a container in a tagged list.
    TaggedInner,
    /// Inside a pre-UE5.4 Map/Set where `ByteProperty` is decoded as an enum `FName`.
    TaggedByteEnum {
        allow_none: bool,
    },
    Unversioned,
}

fn read_enum_fname(r: &mut BinaryReader, ctx: &Ctx, allow_none: bool) -> Result<String> {
    let at = r.position();
    let index = r.read_i32()?;
    let number = r.read_i32()?;
    if index < 0 || !(0..256).contains(&number) {
        return Err(ParseError::InvalidData {
            offset: at,
            message: format!("implausible enum FName ({index}, {number})"),
        });
    }
    let base = ctx
        .pkg
        .names
        .get(index as usize)
        .map(|n| n.name.as_str())
        .ok_or(ParseError::IndexOutOfRange {
            offset: at,
            index: index as i64,
            len: ctx.pkg.names.len(),
        })?;
    if base.is_empty() || (!allow_none && base == "None") {
        return Err(ParseError::InvalidData {
            offset: at,
            message: format!("implausible enum FName `{base}`"),
        });
    }
    Ok(if number > 0 {
        format!("{base}_{}", number - 1)
    } else {
        base.to_string()
    })
}

fn count(r: &mut BinaryReader) -> Result<usize> {
    let n = r.read_i32()?;
    if n < 0 || n as usize > MAX_ITEMS || n as usize > r.remaining().max(1) * 8 {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("implausible element count {n}"),
        });
    }
    Ok(n as usize)
}

fn read_value(
    r: &mut BinaryReader,
    ctx: &Ctx,
    ty: &PropType,
    mode: Mode,
    depth: usize,
) -> Result<Prop> {
    check_depth(r, depth, "property value")?;
    let tagged = mode != Mode::Unversioned;
    Ok(match ty {
        PropType::Simple(t) => match t.as_str() {
            "BoolProperty" => Prop::Bool(r.read_u8()? != 0),
            "ByteProperty" => match mode {
                Mode::Tagged(8) => Prop::Name(ctx.name(r)?),
                Mode::TaggedByteEnum { allow_none } => {
                    Prop::Name(read_enum_fname(r, ctx, allow_none)?)
                }
                _ => Prop::Int(r.read_u8()? as i64),
            },
            "Int8Property" => Prop::Int(r.read_i8()? as i64),
            "Int16Property" => Prop::Int(r.read_i16()? as i64),
            "UInt16Property" => Prop::Int(r.read_u16()? as i64),
            "IntProperty" => Prop::Int(r.read_i32()? as i64),
            "UInt32Property" => Prop::Int(r.read_u32()? as i64),
            "Int64Property" => Prop::Int(r.read_i64()?),
            "UInt64Property" => Prop::Int(r.read_u64()? as i64),
            "FloatProperty" => Prop::Float(r.read_f32()? as f64),
            "DoubleProperty" => Prop::Float(r.read_f64()?),
            "NameProperty" => Prop::Name(ctx.name(r)?),
            "EnumProperty" => Prop::Name(ctx.name(r)?),
            "StrProperty" | "Utf8StrProperty" | "AnsiStrProperty" | "VerseStringProperty" => {
                Prop::Str(read_fstring_fixed(r)?)
            }
            "TextProperty" => Prop::Str(read_text(r, ctx)?),
            "ObjectProperty" | "ClassProperty" | "InterfaceProperty" | "WeakObjectProperty" => {
                Prop::Object(r.read_i32()?)
            }
            "LazyObjectProperty" => {
                r.skip(16)?;
                Prop::Opaque
            }
            "SoftObjectProperty" | "SoftClassProperty" | "AssetObjectProperty" => {
                Prop::Soft(read_soft_path(r, ctx)?)
            }
            "DelegateProperty" => {
                r.read_i32()?;
                Prop::Name(ctx.name(r)?)
            }
            "MulticastDelegateProperty"
            | "MulticastInlineDelegateProperty"
            | "MulticastSparseDelegateProperty" => {
                let n = count(r)?;
                for _ in 0..n {
                    r.read_i32()?;
                    ctx.name(r)?;
                }
                Prop::Opaque
            }
            "FieldPathProperty" => {
                let n = count(r)?;
                let mut path = Vec::new();
                for _ in 0..n {
                    path.push(ctx.name(r)?);
                }
                r.read_i32()?;
                Prop::Name(path.join("."))
            }
            other => {
                return Err(ParseError::Unsupported(format!("property type {other}")));
            }
        },
        PropType::Enum { inner, name } => {
            if matches!(mode, Mode::Tagged(1))
                && matches!(&**inner, PropType::Simple(t) if t == "ByteProperty")
            {
                Prop::Int(r.read_u8()? as i64)
            } else if tagged {
                Prop::Name(ctx.name(r)?)
            } else {
                let v = read_value(r, ctx, inner, mode, depth + 1)?
                    .as_i64()
                    .unwrap_or(0);
                match ctx.mappings.as_ref().and_then(|m| m.enum_name(name, v)) {
                    Some(n) => Prop::Name(n.to_string()),
                    None => Prop::Int(v),
                }
            }
        }
        PropType::Struct(s) => read_struct(r, ctx, s, mode, depth + 1)?,
        PropType::Optional(inner) => {
            if r.read_i32()? != 0 {
                read_value(r, ctx, inner, inner_mode(mode), depth + 1)?
            } else {
                Prop::Opaque
            }
        }
        PropType::Array(inner) if matches!(&**inner, PropType::Simple(t) if t == "ByteProperty") => {
            let n = r.read_i32()?;
            if let Mode::Tagged(sz) = mode {
                if n > 0
                    && (n as usize) <= MAX_ITEMS
                    && (n as usize).checked_mul(8).and_then(|b| b.checked_add(4)) == Some(sz)
                {
                    let n = n as usize;
                    let mut items = Vec::with_capacity(n.min(4096));
                    for _ in 0..n {
                        items.push(Prop::Name(ctx.name(r)?));
                    }
                    return Ok(Prop::Array(items));
                }
            }
            if n < 0 || n as usize > MAX_BYTE_ARRAY || n as usize > r.remaining() {
                return Err(ParseError::InvalidData {
                    offset: r.position(),
                    message: format!("implausible byte array count {n}"),
                });
            }
            Prop::ByteArray(r.read_bytes(n as usize)?.to_vec())
        }
        PropType::Array(inner) | PropType::Set(inner) => {
            let is_set = matches!(ty, PropType::Set(_));
            if is_set
                && tagged
                && ctx.ue5 < VER_UE5_PROPERTY_TAG_COMPLETE_TYPE_NAME
                && matches!(&**inner, PropType::Simple(t) if t == "ByteProperty")
            {
                let start = r.position();
                for candidate in [
                    Mode::TaggedByteEnum { allow_none: false },
                    Mode::TaggedInner,
                    Mode::TaggedByteEnum { allow_none: true },
                ] {
                    r.seek(start);
                    if let Ok(prop) = read_set_body(r, ctx, inner, candidate, depth, tagged) {
                        if r.remaining() == 0 {
                            return Ok(prop);
                        }
                    }
                }
                r.seek(start);
                return read_set_body(r, ctx, inner, inner_mode(mode), depth, tagged);
            }
            if is_set {
                read_set_body(r, ctx, inner, inner_mode(mode), depth, tagged)?
            } else {
                read_array_body(r, ctx, inner, inner_mode(mode), depth, tagged)?
            }
        }
        PropType::Map(k, v) => {
            let k_is_byte = matches!(&**k, PropType::Simple(t) if t == "ByteProperty");
            let v_is_byte = matches!(&**v, PropType::Simple(t) if t == "ByteProperty");
            if tagged
                && ctx.ue5 < VER_UE5_PROPERTY_TAG_COMPLETE_TYPE_NAME
                && (k_is_byte || v_is_byte)
            {
                let start = r.position();
                let inner = inner_mode(mode);
                let candidates: &[(Mode, Mode)] = match (k_is_byte, v_is_byte) {
                    (true, false) => &[
                        (Mode::TaggedByteEnum { allow_none: false }, inner),
                        (inner, inner),
                        (Mode::TaggedByteEnum { allow_none: true }, inner),
                    ],
                    (false, true) => &[
                        (inner, Mode::TaggedByteEnum { allow_none: false }),
                        (inner, inner),
                        (inner, Mode::TaggedByteEnum { allow_none: true }),
                    ],
                    (true, true) => &[
                        (
                            Mode::TaggedByteEnum { allow_none: false },
                            Mode::TaggedByteEnum { allow_none: false },
                        ),
                        (Mode::TaggedByteEnum { allow_none: false }, inner),
                        (inner, Mode::TaggedByteEnum { allow_none: false }),
                        (inner, inner),
                        (
                            Mode::TaggedByteEnum { allow_none: true },
                            Mode::TaggedByteEnum { allow_none: true },
                        ),
                        (Mode::TaggedByteEnum { allow_none: true }, inner),
                        (inner, Mode::TaggedByteEnum { allow_none: true }),
                    ],
                    (false, false) => &[],
                };
                for &(km, vm) in candidates {
                    r.seek(start);
                    if let Ok(prop) = read_map_body(r, ctx, k, v, km, vm, depth) {
                        if r.remaining() == 0 {
                            return Ok(prop);
                        }
                    }
                }
                r.seek(start);
                return read_map_body(r, ctx, k, v, inner, inner, depth);
            }
            read_map_body(r, ctx, k, v, inner_mode(mode), inner_mode(mode), depth)?
        }
    })
}

fn read_set_body(
    r: &mut BinaryReader,
    ctx: &Ctx,
    inner: &PropType,
    item_mode: Mode,
    depth: usize,
    tagged: bool,
) -> Result<Prop> {
    let removed = count(r)?;
    for _ in 0..removed {
        read_value(r, ctx, inner, item_mode, depth + 1)?;
    }
    read_array_body(r, ctx, inner, item_mode, depth, tagged)
}

fn read_array_body(
    r: &mut BinaryReader,
    ctx: &Ctx,
    inner: &PropType,
    item_mode: Mode,
    depth: usize,
    tagged: bool,
) -> Result<Prop> {
    let n = count(r)?;
    let mut inner = inner.clone();
    let struct_array = tagged && matches!(&inner, PropType::Simple(t) if t == "StructProperty");
    if struct_array && ctx.ue4 < VER_UE4_INNER_ARRAY_TAG_INFO {
        // Older arrays omit the struct name. Each reflected element still
        // has its own None-terminated property list.
        inner = PropType::Struct(String::new());
    } else if struct_array && ctx.ue5 < VER_UE5_PROPERTY_TAG_COMPLETE_TYPE_NAME {
        // Inner tag naming the element struct.
        ctx.name(r)?;
        ctx.name(r)?;
        r.read_i64()?; // size + array index
        let s = ctx.name(r)?;
        if ctx.ue4 >= VER_UE4_STRUCT_GUID_IN_PROPERTY_TAG {
            r.skip(16)?;
        }
        if ctx.ue4 >= VER_UE4_PROPERTY_GUID_IN_PROPERTY_TAG && r.read_u8()? != 0 {
            r.skip(16)?;
        }
        if ctx.ue5 >= VER_UE5_PROPERTY_TAG_EXTENSION {
            let ext = r.read_u8()?;
            if ext & 0x02 != 0 {
                r.skip(2)?;
            }
        }
        inner = PropType::Struct(s);
    }
    let mut items = Vec::with_capacity(n.min(4096));
    for _ in 0..n {
        items.push(read_value(r, ctx, &inner, item_mode, depth + 1)?);
    }
    Ok(Prop::Array(items))
}

fn read_map_body(
    r: &mut BinaryReader,
    ctx: &Ctx,
    k: &PropType,
    v: &PropType,
    k_mode: Mode,
    v_mode: Mode,
    depth: usize,
) -> Result<Prop> {
    let removed = count(r)?;
    for _ in 0..removed {
        read_value(r, ctx, k, k_mode, depth + 1)?;
    }
    let n = count(r)?;
    let mut items = Vec::with_capacity(n.min(4096));
    for _ in 0..n {
        let key = read_value(r, ctx, k, k_mode, depth + 1)?;
        let val = read_value(r, ctx, v, v_mode, depth + 1)?;
        items.push((key, val));
    }
    Ok(Prop::Map(items))
}

fn inner_mode(m: Mode) -> Mode {
    match m {
        Mode::Unversioned => Mode::Unversioned,
        _ => Mode::TaggedInner,
    }
}

fn read_soft_path(r: &mut BinaryReader, ctx: &Ctx) -> Result<String> {
    if ctx.pkg.header.soft_object_path_count > 0 {
        return Ok(format!("#{}", r.read_i32()?));
    }
    let asset = if ctx.ue5 >= VER_UE5_FSOFTOBJECTPATH_REMOVE_ASSET_PATH_FNAMES {
        let package = ctx.name(r)?;
        let asset = ctx.name(r)?;
        if asset == "None" {
            package
        } else {
            format!("{package}.{asset}")
        }
    } else {
        ctx.name(r)?
    };
    let sub = read_fstring_fixed(r)?;
    Ok(if sub.is_empty() {
        asset
    } else {
        format!("{asset}:{sub}")
    })
}

fn read_text(r: &mut BinaryReader, ctx: &Ctx) -> Result<String> {
    let _flags = r.read_u32()?;
    let history = r.read_i8()?;
    match history {
        -1 => {
            if r.read_i32()? != 0 {
                read_fstring_fixed(r)
            } else {
                Ok(String::new())
            }
        }
        0 => {
            read_fstring_fixed(r)?;
            read_fstring_fixed(r)?;
            read_fstring_fixed(r)
        }
        11 => {
            let table = ctx.name(r)?;
            let key = read_fstring_fixed(r)?;
            Ok(format!("{table}:{key}"))
        }
        h => Err(ParseError::Unsupported(format!("FText history type {h}"))),
    }
}

/// Binary layout of the engine's native structs: element kind and count.
enum Native {
    Reals(usize),
    F32(usize),
    I32(usize),
    Bytes(usize),
    BoxReal(usize),
    PerPlatform(usize),
    PerQuality(usize),
    TagContainer,
    SoftPath,
    RichCurveKey,
}

fn native(name: &str) -> Option<Native> {
    use Native::*;
    Some(match name {
        "Vector" | "Rotator" => Reals(3),
        "Vector2D" => Reals(2),
        "Vector4" | "Quat" | "Plane" | "Sphere" => Reals(4),
        "TwoVectors" => Reals(6),
        "Matrix" => Reals(16),
        "Box" => BoxReal(3),
        "Box2D" => BoxReal(2),
        "Vector3f" | "Rotator3f" | "IntVector" => F32(3),
        "Vector2f" => F32(2),
        "Vector4f" | "Quat4f" | "LinearColor" | "Plane4f" => F32(4),
        "Vector3d" => Reals(3),
        "IntPoint" | "Int32Point" => I32(2),
        "IntVector4" => I32(4),
        "Color" => Bytes(4),
        "Guid" | "GUID" => Bytes(16),
        "DateTime" | "Timespan" => Bytes(8),
        "FrameNumber" | "NavAgentSelector" => I32(1),
        "PerPlatformFloat" | "PerPlatformInt" | "PerPlatformBool" => PerPlatform(4),
        "PerQualityLevelInt" | "PerQualityLevelFloat" => PerQuality(4),
        "GameplayTagContainer" => TagContainer,
        "SoftObjectPath" | "SoftClassPath" | "StringAssetReference" | "StringClassReference" => {
            SoftPath
        }
        "RichCurveKey" => RichCurveKey,
        "SimpleCurveKey" => F32(2),
        _ => return None,
    })
}

fn anim_phys_ver(ctx: &Ctx) -> i32 {
    if let Some(cv) = ctx.custom_version(0x29E575DD, 0xE0A34627, 0x9D10D276, 0x232CDCEA) {
        return cv;
    }
    let v = |a, b| ctx.at_least(a, b);
    if v(4, 20) {
        17
    } else if v(4, 19) {
        16
    } else if v(4, 18) {
        12
    } else if v(4, 17) {
        7
    } else if v(4, 16) {
        3
    } else {
        0
    }
}

pub(super) fn read_smart_name(r: &mut BinaryReader, ctx: &Ctx) -> Result<String> {
    let display = ctx.name(r)?;
    let apv = anim_phys_ver(ctx);
    if apv < 5 {
        r.skip(2)?; // UID
    }
    if apv < 10 {
        r.skip(16)?; // Guid
    }
    Ok(display)
}

fn read_struct(
    r: &mut BinaryReader,
    ctx: &Ctx,
    name: &str,
    mode: Mode,
    depth: usize,
) -> Result<Prop> {
    check_depth(r, depth, "struct")?;
    if name == "SmartName" {
        return Ok(Prop::Name(read_smart_name(r, ctx)?));
    }
    if let Some(kind) = native(name) {
        let mut vals = Vec::new();
        match kind {
            Native::Reals(n) => {
                for _ in 0..n {
                    vals.push(ctx.real(r)?);
                }
            }
            Native::F32(n) => {
                for _ in 0..n {
                    vals.push(r.read_f32()? as f64);
                }
            }
            Native::I32(n) => {
                for _ in 0..n {
                    vals.push(r.read_i32()? as f64);
                }
            }
            Native::Bytes(n) => {
                for b in r.read_bytes(n)? {
                    vals.push(*b as f64);
                }
            }
            Native::BoxReal(n) => {
                for _ in 0..n * 2 {
                    vals.push(ctx.real(r)?);
                }
                r.read_u8()?;
            }
            Native::PerPlatform(size) => {
                r.read_i32()?; // bCooked
                let raw = r.read_bytes(size)?;
                vals.push(if name == "PerPlatformFloat" {
                    f32::from_le_bytes(raw.try_into().unwrap()) as f64
                } else {
                    i32::from_le_bytes(raw.try_into().unwrap()) as f64
                });
            }
            Native::PerQuality(size) => {
                r.read_i32()?;
                let raw = r.read_bytes(size)?;
                vals.push(i32::from_le_bytes(raw.try_into().unwrap()) as f64);
                let n = count(r)?;
                r.skip(n * (4 + size))?;
            }
            Native::TagContainer => {
                let n = count(r)?;
                for _ in 0..n {
                    ctx.name(r)?;
                }
            }
            Native::SoftPath => return Ok(Prop::Soft(read_soft_path(r, ctx)?)),
            Native::RichCurveKey => {
                let interp = r.read_u8()?;
                r.skip(2)?; // TangentMode, TangentWeightMode
                for _ in 0..6 {
                    vals.push(r.read_f32()? as f64);
                }
                vals.push(interp as f64); // Keep the six float fields at their original indices.
            }
        }
        return Ok(Prop::Native(name.to_string(), vals));
    }
    let props = match mode {
        Mode::Unversioned => {
            let m = ctx.mappings.clone().ok_or_else(|| {
                ParseError::Unsupported("unversioned struct without --usmap".into())
            })?;
            read_unversioned_at(r, ctx, &m, name, depth + 1)?
        }
        _ => read_tagged_at(r, ctx, depth + 1)?,
    };
    Ok(Prop::Struct(name.to_string(), props))
}

/// `UObject::Serialize` tail after properties: an optional object GUID.
pub fn skip_object_guid(r: &mut BinaryReader) -> Result<()> {
    if r.read_i32()? != 0 {
        r.skip(16)?;
    }
    Ok(())
}

/// Skips UE 5.4+ (`ue5 >= 1011`) root `UObject` `EClassSerializationControlExtension`
/// before reading tagged properties. No-op for unversioned or pre-5.4 packages.
pub fn skip_class_serialization_control(r: &mut BinaryReader, ctx: &Ctx) -> Result<()> {
    if !ctx.unversioned_props && ctx.ue5 >= VER_UE5_PROPERTY_TAG_EXTENSION {
        let ext = r.read_u8()?;
        if ext & 0x02 != 0 {
            r.read_u8()?; // EOverriddenPropertyOperation
        }
    }
    Ok(())
}

/// An array whose elements could not be read, kept at its length: one
/// opaque value each.
fn unread_array(ty: &PropType, bytes: &[u8]) -> Prop {
    let count = bytes
        .get(..4)
        .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .filter(|&n| n > 0 && n as usize <= bytes.len());
    match (ty, count) {
        (PropType::Array(_), Some(n)) => Prop::Array((0..n).map(|_| Prop::Opaque).collect()),
        _ => Prop::Opaque,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::BinaryWriter;
    use crate::package::primitives::FGuid;
    use crate::package::{
        EngineGeneration, NameTableEntry, Package, PackageHeader, PACKAGE_FILE_TAG,
    };

    #[test]
    fn zero_masked_numeric_structs_match_explicit_zeroes() {
        let pkg = test_pkg(&["None"], 522);
        let ctx = Ctx::new(&pkg).unwrap();
        for name in ["Vector", "LinearColor", "Color", "Box", "IntPoint"] {
            let mut r = BinaryReader::new(&[0; 64]);
            let explicit = read_struct(&mut r, &ctx, name, Mode::Unversioned, 0).unwrap();
            assert_eq!(zero_value(&PropType::Struct(name.into())), explicit);
        }
        for name in ["Guid", "CustomStruct"] {
            assert_eq!(
                zero_value(&PropType::Struct(name.into())),
                Prop::Struct(name.into(), Props::default())
            );
        }
    }

    #[test]
    fn unread_array_keeps_its_length() {
        let array = PropType::Array(Box::new(PropType::Simple("StructProperty".into())));
        let mut bytes = 3i32.to_le_bytes().to_vec();
        bytes.extend_from_slice(&[0xAA; 20]);
        match unread_array(&array, &bytes) {
            Prop::Array(items) => assert_eq!(items.len(), 3),
            _ => panic!("length lost"),
        }
        // A count the payload cannot hold, or another type, stays opaque.
        assert!(matches!(
            unread_array(&array, &99i32.to_le_bytes()),
            Prop::Opaque
        ));
        let simple = PropType::Simple("IntProperty".into());
        assert!(matches!(unread_array(&simple, &bytes), Prop::Opaque));
    }

    fn test_pkg(names: &[&str], file_ver_ue4: i32) -> Package {
        Package {
            header: PackageHeader {
                tag: PACKAGE_FILE_TAG,
                generation: EngineGeneration::Ue4,
                version: file_ver_ue4,
                licensee_version: 0,
                legacy_file_version: -7,
                file_version_ue4: file_ver_ue4,
                file_version_ue5: 0,
                total_header_size: 0,
                custom_versions: Vec::new(),
                folder_name: String::new(),
                package_flags: 0,
                name_count: names.len() as i32,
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
                unversioned: false,
                soft_object_path_count: 0,
            },
            names: names
                .iter()
                .map(|s| NameTableEntry {
                    name: (*s).to_string(),
                    ..Default::default()
                })
                .collect(),
            imports: Vec::new(),
            exports: Vec::new(),
            reverse_bytes: false,
            source_dir: None,
        }
    }

    fn write_fname(w: &mut BinaryWriter, idx: i32) {
        w.write_i32(idx);
        w.write_i32(0);
    }

    #[test]
    fn tagged_props_gate_struct_and_property_guids_by_ue4_version() {
        // 0=Items 1=ArrayProperty 2=StructProperty 3=MyPair 4=Count 5=IntProperty 6=None
        let names = [
            "Items",
            "ArrayProperty",
            "StructProperty",
            "MyPair",
            "Count",
            "IntProperty",
            "None",
        ];

        let build_payload = |ue4: i32| -> Vec<u8> {
            let mut w = BinaryWriter::new();
            // Outer property: Items : ArrayProperty(StructProperty)
            write_fname(&mut w, 0);
            write_fname(&mut w, 1);

            let mut arr_payload = BinaryWriter::new();
            arr_payload.write_i32(1); // count = 1 element
            if ue4 >= VER_UE4_INNER_ARRAY_TAG_INFO {
                write_fname(&mut arr_payload, 0); // inner name
                write_fname(&mut arr_payload, 2); // inner StructProperty
                arr_payload.write_i32(16); // element payload size (roughly)
                arr_payload.write_i32(0); // array index
                write_fname(&mut arr_payload, 3); // struct name MyPair
                if ue4 >= VER_UE4_STRUCT_GUID_IN_PROPERTY_TAG {
                    FGuid::default().write(&mut arr_payload);
                }
                if ue4 >= VER_UE4_PROPERTY_GUID_IN_PROPERTY_TAG {
                    arr_payload.write_u8(0); // HasPropertyGuid
                }
            }
            if ue4 >= 482 {
                // UE4.9 has tagged elements but no inner tag naming the struct.
                // Struct element: Count=42, None
                write_fname(&mut arr_payload, 4);
                write_fname(&mut arr_payload, 5);
                arr_payload.write_i32(4);
                arr_payload.write_i32(0);
                if ue4 >= VER_UE4_PROPERTY_GUID_IN_PROPERTY_TAG {
                    arr_payload.write_u8(0);
                }
                arr_payload.write_i32(42);
                write_fname(&mut arr_payload, 6);
            } else {
                // Pre-500 raw struct bytes (1 element, no inner tag)
                arr_payload.write_i32(42);
            }
            let arr_bytes = arr_payload.into_bytes();

            w.write_i32(arr_bytes.len() as i32);
            w.write_i32(0); // array index
            if ue4 >= VER_UE4_ARRAY_PROPERTY_INNER_TAGS {
                write_fname(&mut w, 2); // StructProperty
            }
            if ue4 >= VER_UE4_PROPERTY_GUID_IN_PROPERTY_TAG {
                w.write_u8(0);
            }
            w.write_bytes(&arr_bytes);

            // Second property: DirectStruct : StructProperty(MyPair) containing Count=7
            write_fname(&mut w, 3);
            write_fname(&mut w, 2);
            let mut inner_struct = BinaryWriter::new();
            write_fname(&mut inner_struct, 4);
            write_fname(&mut inner_struct, 5);
            inner_struct.write_i32(4);
            inner_struct.write_i32(0);
            if ue4 >= VER_UE4_PROPERTY_GUID_IN_PROPERTY_TAG {
                inner_struct.write_u8(0);
            }
            inner_struct.write_i32(7);
            write_fname(&mut inner_struct, 6);
            let inner_bytes = inner_struct.into_bytes();

            w.write_i32(inner_bytes.len() as i32);
            w.write_i32(0);
            write_fname(&mut w, 3);
            if ue4 >= VER_UE4_STRUCT_GUID_IN_PROPERTY_TAG {
                FGuid::default().write(&mut w);
            }
            if ue4 >= VER_UE4_PROPERTY_GUID_IN_PROPERTY_TAG {
                w.write_u8(0);
            }
            w.write_bytes(&inner_bytes);

            write_fname(&mut w, 6); // None
            w.into_bytes()
        };

        for ue4 in [434, 482, 500, 522] {
            let pkg = test_pkg(&names, ue4);
            let ctx = Ctx::new(&pkg).unwrap();
            let bytes = build_payload(ue4);
            let mut r = BinaryReader::new(&bytes);
            let props = read_tagged(&mut r, &ctx).unwrap();
            assert_eq!(r.remaining(), 0, "unconsumed tail for ue4={ue4}");
            let s = props.get("MyPair").and_then(Prop::as_struct).unwrap();
            assert_eq!(s.get("Count").and_then(Prop::as_i64), Some(7));
            if ue4 >= 482 {
                let elem = props
                    .get("Items")
                    .and_then(|p| p.as_array().first())
                    .and_then(Prop::as_struct)
                    .unwrap();
                assert_eq!(elem.get("Count").and_then(Prop::as_i64), Some(42));
            }
        }
    }

    #[test]
    fn byte_property_array_exceeding_16mib_reads_as_byte_array() {
        let names = ["Blob", "ArrayProperty", "ByteProperty", "None"];
        let pkg = test_pkg(&names, 522);
        let ctx = Ctx::new(&pkg).unwrap();

        let byte_len = (16 * 1024 * 1024) + 128;
        let mut w = BinaryWriter::new();
        write_fname(&mut w, 0); // Blob
        write_fname(&mut w, 1); // ArrayProperty
        w.write_i32((4 + byte_len) as i32);
        w.write_i32(0); // array index
        write_fname(&mut w, 2); // ByteProperty
        w.write_u8(0); // HasPropertyGuid = 0
        w.write_i32(byte_len as i32);
        let mut raw = vec![0x5Au8; byte_len];
        raw[0] = 0x11;
        raw[byte_len - 1] = 0xEE;
        w.write_bytes(&raw);
        write_fname(&mut w, 3); // None

        let bytes = w.into_bytes();
        let mut r = BinaryReader::new(&bytes);
        let props = read_tagged(&mut r, &ctx).unwrap();
        assert_eq!(r.remaining(), 0);
        let got = props.get("Blob").and_then(Prop::as_bytes).unwrap();
        assert_eq!(got.len(), byte_len);
        assert_eq!(got[0], 0x11);
        assert_eq!(got[byte_len - 1], 0xEE);
    }

    #[test]
    fn array_of_byte_property_enum_and_empty_pre54_and_ue54() {
        // Pre-UE5.4: ArrayProperty(ByteProperty) where payload is 4 + 8*n -> Vec<Prop::Name>,
        // empty (n == 0) does not divide by zero, and raw byte array stays ByteArray.
        let names = [
            "None",
            "LayerFormat",
            "ArrayProperty",
            "ByteProperty",
            "TSF_BGRA8",
            "TSF_RGBA16",
            "RawBytes",
            "EmptyBytes",
        ];
        let pkg = test_pkg(&names, 522);
        let ctx = Ctx::new(&pkg).unwrap();

        let mut w = BinaryWriter::new();
        // 1. LayerFormat: 2 enum FNames (4 + 16 = 20 bytes)
        write_fname(&mut w, 1);
        write_fname(&mut w, 2);
        w.write_i32(20);
        w.write_i32(0);
        write_fname(&mut w, 3);
        w.write_u8(0);
        w.write_i32(2);
        write_fname(&mut w, 4);
        write_fname(&mut w, 5);

        // 2. EmptyBytes: 0 elements (4 bytes)
        write_fname(&mut w, 7);
        write_fname(&mut w, 2);
        w.write_i32(4);
        w.write_i32(0);
        write_fname(&mut w, 3);
        w.write_u8(0);
        w.write_i32(0);

        // 3. RawBytes: 3 raw bytes (4 + 3 = 7 bytes)
        write_fname(&mut w, 6);
        write_fname(&mut w, 2);
        w.write_i32(7);
        w.write_i32(0);
        write_fname(&mut w, 3);
        w.write_u8(0);
        w.write_i32(3);
        w.write_bytes(&[1, 2, 3]);

        write_fname(&mut w, 0); // None
        let bytes = w.into_bytes();
        let mut r = BinaryReader::new(&bytes);
        let props = read_tagged(&mut r, &ctx).unwrap();
        assert_eq!(r.remaining(), 0);
        assert_eq!(
            props.get("LayerFormat").unwrap().as_array(),
            &[
                Prop::Name("TSF_BGRA8".into()),
                Prop::Name("TSF_RGBA16".into())
            ]
        );
        assert_eq!(props.get("EmptyBytes").unwrap().as_bytes(), Some(&[][..]));
        assert_eq!(
            props.get("RawBytes").unwrap().as_bytes(),
            Some(&[1u8, 2, 3][..])
        );

        // UE5.4+: Type tree carries ByteProperty(1: ETextureSourceFormat(1: /Script/Engine))
        let ue5_names = [
            "None",
            "LayerFormat",
            "ArrayProperty",
            "ByteProperty",
            "ETextureSourceFormat",
            "/Script/Engine",
            "TSF_G16",
            "ModeMap",
            "MapProperty",
            "StrProperty",
            "StandaloneByteEnum",
            "RawBytes",
        ];
        let mut ue5_pkg = test_pkg(&ue5_names, 522);
        ue5_pkg.header.generation = EngineGeneration::Ue5;
        ue5_pkg.header.file_version_ue5 = 1018;
        let ue5_ctx = Ctx::new(&ue5_pkg).unwrap();

        let mut w5 = BinaryWriter::new();
        // EClassSerializationControlExtension = 0x00
        w5.write_u8(0);

        // LayerFormat: ArrayProperty(1: ByteProperty(1: ETextureSourceFormat(1: /Script/Engine)))
        write_fname(&mut w5, 1);
        write_fname(&mut w5, 2);
        w5.write_i32(1);
        write_fname(&mut w5, 3);
        w5.write_i32(1);
        write_fname(&mut w5, 4);
        w5.write_i32(1);
        write_fname(&mut w5, 5);
        w5.write_i32(0);
        w5.write_i32(12); // payload: count=1 + 1 FName
        w5.write_u8(0); // flags
        w5.write_i32(1);
        write_fname(&mut w5, 6);

        // ModeMap: MapProperty(StrProperty, ByteProperty(ETextureSourceFormat)) -> tests Mode::TaggedInner
        write_fname(&mut w5, 7);
        write_fname(&mut w5, 8);
        w5.write_i32(2);
        write_fname(&mut w5, 9);
        w5.write_i32(0);
        write_fname(&mut w5, 3);
        w5.write_i32(1);
        write_fname(&mut w5, 4);
        w5.write_i32(0);
        let mut map_buf = BinaryWriter::new();
        map_buf.write_i32(0); // removed
        map_buf.write_i32(1); // 1 pair
        crate::package::primitives::write_fstring_fixed(&mut map_buf, "k");
        write_fname(&mut map_buf, 6);
        let map_bytes = map_buf.into_bytes();
        w5.write_i32(map_bytes.len() as i32);
        w5.write_u8(0);
        w5.write_bytes(&map_bytes);

        // StandaloneByteEnum with 1-byte tagged size
        write_fname(&mut w5, 10);
        write_fname(&mut w5, 3);
        w5.write_i32(1);
        write_fname(&mut w5, 4);
        w5.write_i32(0);
        w5.write_i32(1); // size = 1
        w5.write_u8(0);
        w5.write_u8(7);

        // RawBytes: ArrayProperty(ByteProperty) without inner enum -> Prop::ByteArray
        write_fname(&mut w5, 11);
        write_fname(&mut w5, 2);
        w5.write_i32(1);
        write_fname(&mut w5, 3);
        w5.write_i32(0);
        w5.write_i32(6);
        w5.write_u8(0);
        w5.write_i32(2);
        w5.write_bytes(&[0xAB, 0xCD]);

        write_fname(&mut w5, 0); // None
        let b5 = w5.into_bytes();
        let mut r5 = BinaryReader::new(&b5);
        skip_class_serialization_control(&mut r5, &ue5_ctx).unwrap();
        let props5 = ue5_ctx.read_object_props(&mut r5, "Texture2D").unwrap();
        assert_eq!(r5.remaining(), 0);
        assert_eq!(
            props5.get("LayerFormat").unwrap().as_array(),
            &[Prop::Name("TSF_G16".into())]
        );
        match props5.get("ModeMap").unwrap() {
            Prop::Map(pairs) => assert_eq!(
                pairs,
                &[(Prop::Str("k".into()), Prop::Name("TSF_G16".into()))]
            ),
            other => panic!("expected Map, got {other:?}"),
        }
        assert_eq!(props5.get("StandaloneByteEnum").unwrap().as_i64(), Some(7));
        assert_eq!(
            props5.get("RawBytes").unwrap().as_bytes(),
            Some(&[0xABu8, 0xCD][..])
        );
    }

    #[test]
    fn pre54_map_and_set_of_byte_property_enum_and_raw_u8() {
        // 0=None 1=MapProperty 2=SetProperty 3=StrProperty 4=ByteProperty 5=EnumA 6=EnumB
        // 7=EnumMap 8=RawMap1 9=RawMap2 10=RawMap9 11=KeyEnumMap 12=ByteByteMap
        // 13=EnumSet 14=RawSet 15=EmptySet 16=RemovedMap
        let names = [
            "None",
            "MapProperty",
            "SetProperty",
            "StrProperty",
            "ByteProperty",
            "EnumA",
            "EnumB",
            "EnumMap",
            "RawMap1",
            "RawMap2",
            "RawMap9",
            "KeyEnumMap",
            "ByteByteMap",
            "EnumSet",
            "RawSet",
            "EmptySet",
            "RemovedMap",
        ];
        let pkg = test_pkg(&names, 522);
        let ctx = Ctx::new(&pkg).unwrap();

        let write_map_tag =
            |w: &mut BinaryWriter, name_idx: i32, k_idx: i32, v_idx: i32, body: &[u8]| {
                write_fname(w, name_idx);
                write_fname(w, 1); // MapProperty
                w.write_i32(body.len() as i32);
                w.write_i32(0); // array index
                write_fname(w, k_idx);
                write_fname(w, v_idx);
                w.write_u8(0); // HasPropertyGuid = 0
                w.write_bytes(body);
            };
        let write_set_tag = |w: &mut BinaryWriter, name_idx: i32, inner_idx: i32, body: &[u8]| {
            write_fname(w, name_idx);
            write_fname(w, 2); // SetProperty
            w.write_i32(body.len() as i32);
            w.write_i32(0); // array index
            write_fname(w, inner_idx);
            w.write_u8(0); // HasPropertyGuid = 0
            w.write_bytes(body);
        };

        let mut w = BinaryWriter::new();

        // 1. EnumMap: MapProperty(StrProperty, ByteProperty) with FName values (Challenger 2 repro)
        let mut b = BinaryWriter::new();
        b.write_i32(0); // removed
        b.write_i32(2); // count
        crate::package::primitives::write_fstring_fixed(&mut b, "k1");
        write_fname(&mut b, 5); // EnumA
        crate::package::primitives::write_fstring_fixed(&mut b, "k2");
        write_fname(&mut b, 6); // EnumB
        write_map_tag(&mut w, 7, 3, 4, &b.into_bytes());

        // 2. RawMap1: count == 1 raw u8
        let mut b = BinaryWriter::new();
        b.write_i32(0);
        b.write_i32(1);
        crate::package::primitives::write_fstring_fixed(&mut b, "a");
        b.write_u8(42);
        write_map_tag(&mut w, 8, 3, 4, &b.into_bytes());

        // 3. RawMap2: count == 2 raw u8 (remaining == 8 after "a")
        let mut b = BinaryWriter::new();
        b.write_i32(0);
        b.write_i32(2);
        crate::package::primitives::write_fstring_fixed(&mut b, "a");
        b.write_u8(42);
        crate::package::primitives::write_fstring_fixed(&mut b, "b");
        b.write_u8(99);
        write_map_tag(&mut w, 9, 3, 4, &b.into_bytes());

        // 4. RawMap9: count == 9 raw u8 (remaining >= 8 across many entries)
        let mut b = BinaryWriter::new();
        b.write_i32(0);
        b.write_i32(9);
        for i in 0u8..9 {
            crate::package::primitives::write_fstring_fixed(&mut b, &format!("k{i}"));
            b.write_u8(10 + i);
        }
        write_map_tag(&mut w, 10, 3, 4, &b.into_bytes());

        // 5. KeyEnumMap: MapProperty(ByteProperty(Enum), StrProperty)
        let mut b = BinaryWriter::new();
        b.write_i32(0);
        b.write_i32(2);
        write_fname(&mut b, 5); // EnumA
        crate::package::primitives::write_fstring_fixed(&mut b, "v1");
        write_fname(&mut b, 6); // EnumB
        crate::package::primitives::write_fstring_fixed(&mut b, "v2");
        write_map_tag(&mut w, 11, 4, 3, &b.into_bytes());

        // 6. ByteByteMap: MapProperty(ByteProperty(Enum), ByteProperty(raw u8)) including 0u8
        let mut b = BinaryWriter::new();
        b.write_i32(0);
        b.write_i32(2);
        write_fname(&mut b, 5); // EnumA
        b.write_u8(0);
        write_fname(&mut b, 6); // EnumB
        b.write_u8(20);
        write_map_tag(&mut w, 12, 4, 4, &b.into_bytes());

        // 7. EnumSet: SetProperty(ByteProperty(Enum)) with removed + items
        let mut b = BinaryWriter::new();
        b.write_i32(1); // removed = 1
        write_fname(&mut b, 5); // EnumA
        b.write_i32(2); // count = 2
        write_fname(&mut b, 5); // EnumA
        write_fname(&mut b, 6); // EnumB
        write_set_tag(&mut w, 13, 4, &b.into_bytes());

        // 8. RawSet: SetProperty(ByteProperty(raw u8)) with removed + items
        let mut b = BinaryWriter::new();
        b.write_i32(1); // removed = 1
        b.write_u8(7);
        b.write_i32(3); // count = 3
        b.write_u8(11);
        b.write_u8(22);
        b.write_u8(33);
        write_set_tag(&mut w, 14, 4, &b.into_bytes());

        // 9. EmptySet: SetProperty(ByteProperty) empty
        let mut b = BinaryWriter::new();
        b.write_i32(0);
        b.write_i32(0);
        write_set_tag(&mut w, 15, 4, &b.into_bytes());

        // 10. RemovedMap: MapProperty(ByteProperty(Enum), StrProperty) with removed > 0, count == 0
        let mut b = BinaryWriter::new();
        b.write_i32(1);
        write_fname(&mut b, 5);
        b.write_i32(0);
        write_map_tag(&mut w, 16, 4, 3, &b.into_bytes());

        write_fname(&mut w, 0); // None

        let bytes = w.into_bytes();
        let mut r = BinaryReader::new(&bytes);
        let props = read_tagged(&mut r, &ctx).unwrap();
        assert_eq!(r.remaining(), 0);

        assert_eq!(
            props.get("EnumMap"),
            Some(&Prop::Map(vec![
                (Prop::Str("k1".into()), Prop::Name("EnumA".into())),
                (Prop::Str("k2".into()), Prop::Name("EnumB".into())),
            ]))
        );
        assert_eq!(
            props.get("RawMap1"),
            Some(&Prop::Map(vec![(Prop::Str("a".into()), Prop::Int(42))]))
        );
        assert_eq!(
            props.get("RawMap2"),
            Some(&Prop::Map(vec![
                (Prop::Str("a".into()), Prop::Int(42)),
                (Prop::Str("b".into()), Prop::Int(99)),
            ]))
        );
        match props.get("RawMap9").unwrap() {
            Prop::Map(pairs) => {
                assert_eq!(pairs.len(), 9);
                assert_eq!(pairs[0], (Prop::Str("k0".into()), Prop::Int(10)));
                assert_eq!(pairs[8], (Prop::Str("k8".into()), Prop::Int(18)));
            }
            other => panic!("expected RawMap9 Map, got {other:?}"),
        }
        assert_eq!(
            props.get("KeyEnumMap"),
            Some(&Prop::Map(vec![
                (Prop::Name("EnumA".into()), Prop::Str("v1".into())),
                (Prop::Name("EnumB".into()), Prop::Str("v2".into())),
            ]))
        );
        assert_eq!(
            props.get("ByteByteMap"),
            Some(&Prop::Map(vec![
                (Prop::Name("EnumA".into()), Prop::Int(0)),
                (Prop::Name("EnumB".into()), Prop::Int(20)),
            ]))
        );
        assert_eq!(
            props.get("EnumSet").unwrap().as_array(),
            &[Prop::Name("EnumA".into()), Prop::Name("EnumB".into())]
        );
        assert_eq!(
            props.get("RawSet").unwrap().as_array(),
            &[Prop::Int(11), Prop::Int(22), Prop::Int(33)]
        );
        assert_eq!(props.get("EmptySet").unwrap().as_array(), &[]);
        assert_eq!(props.get("RemovedMap"), Some(&Prop::Map(vec![])));

        // 11. Pre-UE5.4 MapProperty(ByteProperty(raw u8), ByteProperty(Enum)) & SetProperty("None")
        let mut w2 = BinaryWriter::new();
        let mut b = BinaryWriter::new();
        b.write_i32(0);
        b.write_i32(1);
        b.write_u8(7);
        write_fname(&mut b, 5); // EnumA
        write_map_tag(&mut w2, 12, 4, 4, &b.into_bytes());

        let mut b = BinaryWriter::new();
        b.write_i32(0);
        b.write_i32(1);
        write_fname(&mut b, 0); // "None"
        write_set_tag(&mut w2, 13, 4, &b.into_bytes());
        write_fname(&mut w2, 0);

        let bytes2 = w2.into_bytes();
        let mut r2 = BinaryReader::new(&bytes2);
        let props2 = read_tagged(&mut r2, &ctx).unwrap();
        assert_eq!(r2.remaining(), 0);
        assert_eq!(
            props2.get("ByteByteMap"),
            Some(&Prop::Map(vec![(Prop::Int(7), Prop::Name("EnumA".into()))]))
        );
        assert_eq!(
            props2.get("EnumSet").unwrap().as_array(),
            &[Prop::Name("None".into())]
        );

        // 12. UE5.4+ (ue5=1018) MapProperty(StrProperty, ByteProperty) without inner enum stays raw u8
        let mut ue5_pkg = test_pkg(&names, 522);
        ue5_pkg.header.generation = EngineGeneration::Ue5;
        ue5_pkg.header.file_version_ue5 = 1018;
        let ue5_ctx = Ctx::new(&ue5_pkg).unwrap();
        let mut w5 = BinaryWriter::new();
        write_fname(&mut w5, 8); // RawMap1
        write_fname(&mut w5, 1); // MapProperty
        w5.write_i32(2);
        write_fname(&mut w5, 3); // StrProperty
        w5.write_i32(0);
        write_fname(&mut w5, 4); // ByteProperty (no inner enum)
        w5.write_i32(0);
        let mut mb = BinaryWriter::new();
        mb.write_i32(0);
        mb.write_i32(1);
        crate::package::primitives::write_fstring_fixed(&mut mb, "a");
        mb.write_u8(42);
        let mb_bytes = mb.into_bytes();
        w5.write_i32(mb_bytes.len() as i32);
        w5.write_u8(0); // flags
        w5.write_bytes(&mb_bytes);
        write_fname(&mut w5, 0);
        let b5 = w5.into_bytes();
        let mut r5 = BinaryReader::new(&b5);
        let p5 = read_tagged(&mut r5, &ue5_ctx).unwrap();
        assert_eq!(r5.remaining(), 0);
        assert_eq!(
            p5.get("RawMap1"),
            Some(&Prop::Map(vec![(Prop::Str("a".into()), Prop::Int(42))]))
        );
    }
}
