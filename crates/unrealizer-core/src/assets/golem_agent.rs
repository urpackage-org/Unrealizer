// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Unreal II Golem agents. GAL chooses channels, rates and blend envelopes at
//! runtime. The binary scripts describe the abilities each selection executes.
//! A file can split these scripts across several independent GemScripts objects.

mod gal;
pub use gal::{gal_actions, GalAction, GalDirective};

use std::collections::BTreeMap;
use std::ops::Range;

use serde::Serialize;

use super::golem::{
    read_f32_le, read_u16_le, read_u32_le, GolemFile, GolemObject, GolemRef, NameBudget,
    PROP_FLOAT, PROP_INT, PROP_OBJ_REF, PROP_STRING,
};
use crate::error::{ParseError, Result};

/// The four tables, concatenated in object order. All ranges and offsets into
/// these tables are rebased from object-local indices to file-wide indices.
#[derive(Debug, Default, Serialize)]
pub struct GemScripts {
    pub scripts: Vec<GemScript>,
    pub items: Vec<GemItem>,
    pub params: Vec<GemParam>,
    /// Original 32-bit words. Each parameter also exposes its typed values.
    pub values: Vec<u32>,
}

/// A 48-byte script header. Script-level parameters include animation notifies.
#[derive(Debug, Serialize)]
pub struct GemScript {
    pub name: String,
    pub fps: f32,
    pub frames: f32,
    pub items: Range<usize>,
    pub params: Range<usize>,
}

/// A 32-byte ability invocation. Bit zero of flags disables execution.
#[derive(Debug, Serialize)]
pub struct GemItem {
    pub ability: String,
    pub thread: u16,
    pub flags: u32,
    pub params: Range<usize>,
}

/// A 16-byte parameter descriptor and the values it references.
/// Script metadata uses an array index where ability parameters store a count.
#[derive(Debug, Serialize)]
pub struct GemParam {
    pub name: String,
    pub value_type: u16,
    pub array_index: Option<u16>,
    pub first_value: usize,
    pub values: Vec<GemValue>,
    pub extra: u32,
}

/// A typed parameter word. Object indices are signed and one-based. A negative
/// index identifies an import, and zero is a null reference.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GemValue {
    Int(i32),
    Float(f32),
    String(String),
    ObjectRef { index: i32, name: Option<String> },
}

/// Named parameters in deterministic order. Multi-value arguments (e.g.
/// NodeActivate's NodeNames) retain their execution order.
pub type ResolvedParams = BTreeMap<String, Vec<GemValue>>;

/// One ability on one thread, including disabled entries for inspection.
#[derive(Debug, Serialize)]
pub struct ResolvedItem {
    pub ability: String,
    pub thread: u16,
    pub disabled: bool,
    pub params: ResolvedParams,
}

/// A binary script with its ordered items and named metadata. No GAL
/// conditions are evaluated and child scripts are not recursively expanded.
#[derive(Debug, Serialize)]
pub struct ResolvedScript {
    pub name: String,
    pub fps: f32,
    pub frames: f32,
    pub params: ResolvedParams,
    pub items: Vec<ResolvedItem>,
}

fn invalid(offset: usize, message: impl Into<String>) -> ParseError {
    ParseError::InvalidData {
        offset: offset as u64,
        message: message.into(),
    }
}

fn required(file: &GolemFile<'_>, obj: &GolemObject, key: &str) -> Result<usize> {
    file.prop_u32(obj, key).map(|n| n as usize).ok_or_else(|| {
        invalid(
            obj.data_range.start,
            format!("missing integer {}.{key}", obj.class_name),
        )
    })
}

/// Read exactly TextLength bytes of Latin-1 GAL from the first local GemAgent,
/// whether in a standalone agent or embedded in a character. Imports are not followed.
pub fn read_gem_agent(raw: &[u8]) -> Result<Option<String>> {
    let file = GolemFile::parse(raw)?;
    let Some(obj) = file.objects.iter().find(|o| o.class_name == "GemAgent") else {
        return Ok(None);
    };
    let len = required(&file, obj, "TextLength")?;
    let text = file.data(obj).get(..len).ok_or_else(|| {
        invalid(
            obj.data_range.start,
            "GemAgent.TextLength exceeds object size",
        )
    })?;
    Ok(Some(text.iter().map(|&b| char::from(b)).collect()))
}

/// Read all local GemScripts tables. A valid LGEM with only imports returns None.
pub fn read_gem_scripts(raw: &[u8]) -> Result<Option<GemScripts>> {
    let file = GolemFile::parse(raw)?;
    let mut out = None;
    let mut names = NameBudget::new(raw.len());
    // Repeated object ranges must not multiply the amount of data decoded.
    let mut remaining = raw.len();
    for obj in file.objects.iter().filter(|o| o.class_name == "GemScripts") {
        remaining = remaining
            .checked_sub(obj.data_range.len())
            .ok_or_else(|| invalid(obj.data_range.start, "excessive GemScripts payloads"))?;
        read_tables(
            &file,
            obj,
            out.get_or_insert_with(GemScripts::default),
            &mut names,
        )?;
    }
    Ok(out)
}

/// A local table's records belong to disjoint ranges. Reject aliases so
/// resolving nested references cannot multiply the output size.
struct Table {
    base: usize,
    used: Vec<bool>,
}

impl Table {
    fn new(base: usize, count: usize) -> Self {
        Self {
            base,
            used: vec![false; count],
        }
    }

    fn claim(&mut self, first: usize, count: usize, offset: usize) -> Result<Range<usize>> {
        let slots = self
            .used
            .get_mut(first..first.saturating_add(count))
            .ok_or_else(|| {
                invalid(
                    offset,
                    format!("invalid GemScripts range {first} + {count}"),
                )
            })?;
        if slots.contains(&true) {
            return Err(invalid(offset, "overlapping GemScripts ranges"));
        }
        slots.fill(true);
        let start = self.base + first;
        Ok(start..start + count)
    }
}

fn string(
    file: &GolemFile<'_>,
    names: &mut NameBudget,
    index: u32,
    offset: usize,
) -> Result<String> {
    let name = file
        .strings
        .get(index as usize)
        .ok_or(ParseError::IndexOutOfRange {
            offset: offset as u64,
            index: index.into(),
            len: file.strings.len(),
        })?;
    names.copy(name, offset)
}

fn decode_value(
    file: &GolemFile<'_>,
    names: &mut NameBudget,
    kind: u16,
    word: u32,
    offset: usize,
) -> Result<GemValue> {
    Ok(match kind {
        PROP_INT => GemValue::Int(word as i32),
        PROP_FLOAT => GemValue::Float(f32::from_bits(word)),
        PROP_STRING => GemValue::String(string(file, names, word, offset)?),
        PROP_OBJ_REF => {
            let index = word as i32;
            let name = match file.resolve_ref(index) {
                GolemRef::Object(i) => Some(names.copy(&file.objects[i].name, offset)?),
                GolemRef::Import(i) => Some(names.copy(&file.imports[i].name, offset)?),
                GolemRef::Null if index == 0 => None,
                GolemRef::Null => {
                    return Err(invalid(offset, format!("invalid object reference {index}")))
                }
            };
            GemValue::ObjectRef { index, name }
        }
        _ => {
            return Err(invalid(
                offset,
                format!("unknown GemScripts value type {kind}"),
            ))
        }
    })
}

fn read_tables(
    file: &GolemFile<'_>,
    obj: &GolemObject,
    out: &mut GemScripts,
    names: &mut NameBudget,
) -> Result<()> {
    let data = file.data(obj);
    let base = obj.data_range.start;
    let ns = required(file, obj, "ScriptCount")?;
    let ni = required(file, obj, "ItemCount")?;
    let np = required(file, obj, "ParamCount")?;
    let nv = required(file, obj, "ValueCount")?;

    // Validate all four spans against this object before allocating or indexing.
    let mut end = 0usize;
    let mut table = |count: usize, stride: usize| -> Result<Range<usize>> {
        let start = end;
        if count > (data.len() - start) / stride {
            return Err(invalid(base + start, "truncated GemScripts table"));
        }
        end += count * stride;
        Ok(start..end)
    };
    let scripts = table(ns, 48)?;
    let items = table(ni, 32)?;
    let params = table(np, 16)?;
    let values = table(nv, 4)?;

    let mut item_table = Table::new(out.items.len(), ni);
    let mut param_table = Table::new(out.params.len(), np);
    let mut value_table = Table::new(out.values.len(), nv);
    for pos in scripts.step_by(48) {
        let items = item_table.claim(
            read_u16_le(data, pos + 6)? as usize,
            read_u16_le(data, pos + 4)? as usize,
            base + pos + 4,
        )?;
        let params = param_table.claim(
            read_u16_le(data, pos + 18)? as usize,
            read_u16_le(data, pos + 16)? as usize,
            base + pos + 16,
        )?;
        out.scripts.push(GemScript {
            name: string(file, names, read_u32_le(data, pos)?, base + pos)?,
            fps: read_f32_le(data, pos + 8)?,
            frames: read_f32_le(data, pos + 12)?,
            items,
            params,
        });
    }
    // Only the parameters claimed by script headers use indexed metadata.
    let metadata = param_table.used.clone();
    for pos in items.step_by(32) {
        out.items.push(GemItem {
            ability: string(file, names, read_u32_le(data, pos)?, base + pos)?,
            thread: read_u16_le(data, pos + 8)?,
            flags: read_u32_le(data, pos + 16)?,
            params: param_table.claim(
                read_u32_le(data, pos + 12)? as usize,
                read_u16_le(data, pos + 10)? as usize,
                base + pos + 10,
            )?,
        });
    }
    for pos in values.clone().step_by(4) {
        out.values.push(read_u32_le(data, pos)?);
    }
    for (pos, is_metadata) in params.step_by(16).zip(metadata) {
        let value_type = read_u16_le(data, pos + 4)?;
        let count = read_u16_le(data, pos + 6)?;
        let first = read_u32_le(data, pos + 8)? as usize;
        let range = value_table.claim(
            first,
            if is_metadata { 1 } else { count as usize },
            base + pos + 8,
        )?;
        let first_value = range.start;
        let typed = out.values[range]
            .iter()
            .enumerate()
            .map(|(i, &word)| {
                decode_value(
                    file,
                    names,
                    value_type,
                    word,
                    base + values.start + (first + i) * 4,
                )
            })
            .collect::<Result<_>>()?;
        out.params.push(GemParam {
            name: string(file, names, read_u32_le(data, pos)?, base + pos)?,
            value_type,
            array_index: is_metadata.then_some(count),
            first_value,
            values: typed,
            extra: read_u32_le(data, pos + 12)?,
        });
    }
    Ok(())
}

/// Resolve table references without following recursive ExecChildScript calls.
pub fn resolve_actions(tables: &GemScripts) -> Vec<ResolvedScript> {
    let params = |range: Range<usize>| {
        let mut result = ResolvedParams::new();
        for param in tables.params.get(range).unwrap_or_default() {
            result
                .entry(param.name.clone())
                .or_default()
                .extend_from_slice(&param.values);
        }
        result
    };
    tables
        .scripts
        .iter()
        .map(|script| ResolvedScript {
            name: script.name.clone(),
            fps: script.fps,
            frames: script.frames,
            params: params(script.params.clone()),
            items: tables
                .items
                .get(script.items.clone())
                .unwrap_or_default()
                .iter()
                .map(|item| ResolvedItem {
                    ability: item.ability.clone(),
                    thread: item.thread,
                    disabled: item.flags & 1 != 0,
                    params: params(item.params.clone()),
                })
                .collect(),
        })
        .collect()
}
