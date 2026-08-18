//! Intermediate Representation (IR): canonical in-memory forms for character
//! assets. All readers produce IR; all writers and exporters consume IR.

pub mod animation;
pub mod character;
pub mod math;
pub mod mesh;
pub mod skeleton;
pub mod texture;

pub use animation::{IrAnimNotify, IrAnimSequence, IrBoneTrack};
pub use character::IrCharacter;
pub use mesh::{IrInfluence, IrMeshMaterial, IrMeshSection, IrMorphTarget, IrSkeletalMesh, IrVertex};
pub use skeleton::{IrBone, IrSkeleton};
pub use texture::{IrTexture, IrTextureMip};
