// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Package parsing: header, name/import/export tables, and the small
//! primitive types they're built from.

pub mod compact_index;
mod export_table;
pub mod fixtures;
mod header;
mod import_table;
mod name_table;
mod object_ref;
mod package_file;
pub mod primitives;
pub mod property_tag;
pub mod ue_version;
pub mod unrealfile;
pub mod zen;

pub use export_table::ExportEntry;
pub use header::{
    CompressedChunk, CustomVersion, EngineGeneration, PackageGeneration, PackageHeader,
    PACKAGE_FILE_TAG,
};
pub use import_table::ImportEntry;
pub use name_table::NameTableEntry;
pub use object_ref::ObjectRef;
#[cfg(test)]
pub use package_file::tests::build_minimal_ue1_package;
pub use package_file::Package;
pub use property_tag::{
    read_property_list, read_property_list_ue4, read_property_list_ue4_versioned, PropertyTag,
};

use std::path::Path;

fn table_count(count: i32, table: &str, offset: u64) -> crate::error::Result<usize> {
    usize::try_from(count).map_err(|_| crate::error::ParseError::InvalidData {
        offset,
        message: format!("negative {table} count {count}"),
    })
}

/// Open a package from a path, returning just the parsed `Package`.
///
/// For UE4/5 paired files, this automatically concatenates the companion
/// `.uexp` if it exists. The raw bytes are discarded here because callers
/// that need them (e.g. export paths) should use `Package::open` directly.
pub fn read_package(path: &Path) -> std::io::Result<Package> {
    let (pkg, _raw) = Package::open(path)?;
    Ok(pkg)
}
