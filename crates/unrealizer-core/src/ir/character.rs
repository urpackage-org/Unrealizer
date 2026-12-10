// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Character aggregate root: the set of assets that must convert together to be
//! a usable character (geometry + skeleton + animation). Materials, textures,
//! and morph targets attach in later phases.

use super::animation::IrAnimSequence;
use super::mesh::IrSkeletalMesh;
use super::skeleton::IrSkeleton;

/// A complete character closure (mesh + skeleton + animations).
///
/// `skeleton` is the authoritative skeleton: for UE1-3 it is the mesh's embedded
/// `RefSkeleton`; for UE4/5 it is the `USkeleton` asset. `mesh.skeleton` mirrors
/// it so a mesh can also be exported standalone.
#[derive(Debug, Clone, PartialEq)]
pub struct IrCharacter {
    pub name: String,
    pub skeleton: IrSkeleton,
    pub mesh: IrSkeletalMesh,
    pub animations: Vec<IrAnimSequence>,
    /// UE2: the mesh's default `MeshAnimation` when it lives in another
    /// package (an import), as `Package.Object`. `animations` is empty then;
    /// callers load the set with `assets::ue2::read_animation_set`.
    pub external_animation: Option<String>,
    /// Optional source metadata carried through the convert path.
    pub source: Option<crate::ir::closure::CharacterSource>,
}

impl IrCharacter {
    pub fn new(name: impl Into<String>) -> Self {
        let name = name.into();
        IrCharacter {
            mesh: IrSkeletalMesh::new(name.clone()),
            name,
            skeleton: IrSkeleton::new(),
            animations: Vec::new(),
            external_animation: None,
            source: None,
        }
    }

    pub fn with_source(mut self, source: crate::ir::closure::CharacterSource) -> Self {
        self.source = Some(source);
        self
    }

    /// Re-sync the mesh's embedded skeleton from the authoritative skeleton.
    pub fn sync_mesh_skeleton(&mut self) {
        self.mesh.skeleton = self.skeleton.clone();
    }
}
