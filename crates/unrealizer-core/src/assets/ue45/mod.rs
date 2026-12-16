// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Cooked UE4/UE5 asset readers shared by both engine generations:
//! properties (tagged and unversioned), `.usmap` mappings, meshes.

pub mod acl;
pub mod anim;
mod anim_curves;
pub mod bulk;
pub mod level;
pub mod material;
pub mod nanite;
pub mod props;
pub mod skeletal_mesh;
pub mod skeleton;
pub mod sound;
pub mod static_mesh;
pub mod texture;
pub mod usmap;
