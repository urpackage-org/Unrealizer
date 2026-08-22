//! Package parsing: header, name/import/export tables, and the small
//! primitive types they're built from.

pub mod compact_index;
mod export_table;
mod header;
mod import_table;
mod name_table;
mod object_ref;
mod package_file;
pub mod primitives;
pub mod property_tag;

pub use export_table::ExportEntry;
pub use header::{
    CompressedChunk, CustomVersion, EngineGeneration, PackageGeneration, PackageHeader,
    PACKAGE_FILE_TAG,
};
pub use import_table::ImportEntry;
pub use name_table::NameTableEntry;
pub use object_ref::ObjectRef;
pub use package_file::Package;
pub use property_tag::{read_property_list, read_property_list_ue4, PropertyTag};
