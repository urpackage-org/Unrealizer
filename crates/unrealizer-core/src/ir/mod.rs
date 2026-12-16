// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Intermediate Representation (IR): canonical in-memory forms for character
//! and material assets. All readers produce IR; all writers and exporters consume IR.

pub mod animation;
pub mod character;
pub mod closure;
pub mod fidelity;
pub mod level;
pub mod material;
pub mod math;
pub mod mesh;
pub mod scale;
pub mod skeleton;
pub mod sound;
pub mod texture;

pub use animation::{
    IrAnimNotify, IrAnimSequence, IrBoneTrack, IrCurveInterp, IrCurveKey, IrFloatCurve,
};
pub use character::IrCharacter;
pub use closure::CharacterClosure;
pub use fidelity::{FidelityDecision, FidelityReport, FidelitySeverity};
pub use level::{IrActor, IrBspPoly, IrLevel, IrLight, IrLightKind};
pub use mesh::{
    IrInfluence, IrMeshMaterial, IrMeshSection, IrMorphSequence, IrMorphTarget, IrSkeletalMesh,
    IrSocket, IrVertex,
};
pub use scale::{
    effective_mesh_scale, fbx_scale_to_cm, gltf_scale_to_m, meters_per_uu_for_generation,
    meters_per_uu_for_title, ExportScaleMode, METERS_PER_UU_UE1_UE2, METERS_PER_UU_UE3,
    METERS_PER_UU_UE45, METERS_PER_UU_UT99_PS2_TALL,
};
pub use skeleton::{IrBone, IrSkeleton};
pub use sound::{AudioFormat, IrSound};
pub use texture::{IrReflection, IrTexture, IrTextureMip, TextureKind};
