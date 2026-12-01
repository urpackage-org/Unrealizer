//! Archive readers: UE4/UE5 `.pak` (v1-v11) and IoStore `.utoc`/`.ucas`,
//! plus UMOD installers.

pub mod aes_key;
pub mod iostore;
pub mod pak;
pub mod source;
pub mod umod;

pub use aes_key::AesKey;
pub use pak::{PakEntry, PakFile};
pub use iostore::{ChunkId, IoEntry, IoStore};
pub mod vfs;
pub use vfs::{GameFiles, LoadedPackage};
