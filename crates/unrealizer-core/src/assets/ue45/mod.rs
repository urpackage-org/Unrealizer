//! Cooked UE4/UE5 asset readers shared by both engine generations:
//! properties (tagged and unversioned), `.usmap` mappings, meshes.

pub mod usmap;
pub mod props;
pub mod bulk;
pub mod static_mesh;
pub mod skeletal_mesh;
pub mod texture;
pub mod level;
