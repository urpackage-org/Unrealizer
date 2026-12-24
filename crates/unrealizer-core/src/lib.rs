// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
#![warn(clippy::all)]

//! Core library for Unrealizer: binary I/O, package parsing, and (in later
//! stages) IR conversion and target-format serialization.

pub mod archive;
pub mod assets;
pub mod binary;
pub mod codecs;
pub mod compression;
pub mod convert;
pub mod diagnose;
pub use convert::provenance::Provenance;
pub use convert::write::ue45::{write_material, write_texture};
pub use convert::write::ConvertedPackage;
pub use convert::{convert_material, convert_texture};
pub mod error;
pub mod export;
pub mod files;
pub mod games;
pub mod ir;
pub mod mapbuild;
pub mod mixer;
pub mod package;
pub mod recipe_file;
pub mod script;
#[doc(hidden)]
pub mod test_support;
pub mod ut2004_port;

pub use error::{ParseError, Result};
