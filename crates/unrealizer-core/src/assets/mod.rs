// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Per-engine asset deserializers (package objects → IR).

pub mod common;
pub mod golem;
pub mod golem_agent;
pub mod level;
pub mod linear;
pub mod matinee;
pub mod psk;
pub mod sound;
pub mod texture;
pub mod ue1;
pub mod ue2;
pub mod ue3;
pub mod ue4;
pub mod ue45;
pub mod ue5;
pub mod xact;

use crate::error::Result;
use crate::ir::IrTexture;
use crate::package::{EngineGeneration, Package};

#[cfg(test)]
fn test_dir(label: &str) -> std::path::PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("unrealizer-{label}-{}-{stamp}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    dir
}

/// Reads one texture export, dispatching to the right per-engine
/// deserializer by `package.header.generation`. UE1/UE2 share the
/// real-asset-validated `assets::texture` reader; UE3 and UE4/5 each have
/// their own platform-data layout.
pub fn read_texture(data: &[u8], package: &Package, export_index: usize) -> Result<IrTexture> {
    match package.header.generation {
        EngineGeneration::Ue1 | EngineGeneration::Ue2 => {
            let export = package.exports.get(export_index).ok_or(
                crate::error::ParseError::IndexOutOfRange {
                    offset: 0,
                    index: export_index as i64,
                    len: package.exports.len(),
                },
            )?;
            if package.header.is_early_ue3_proto()
                && common::export_class_name(package, export).eq_ignore_ascii_case("Texture2D")
            {
                return ue3::early::read_texture2d(package, export, data);
            }
            texture::read_texture_export(package, export, data)
        }
        EngineGeneration::Ue3 => ue3::texture::read_texture(data, package, export_index),
        EngineGeneration::Ue4 | EngineGeneration::Ue5 => {
            let export = package.exports.get(export_index).ok_or(
                crate::error::ParseError::IndexOutOfRange {
                    offset: 0,
                    index: export_index as i64,
                    len: package.exports.len(),
                },
            )?;
            ue45::texture::read_texture(package, export, data, None)
        }
    }
}
