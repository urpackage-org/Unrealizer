// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Physical size of one Unreal unit, before any legacy mesh placement.

use super::mesh::LegacyMeshPlacement;
use crate::games::catalog::Title;
use crate::package::EngineGeneration;

/// 16 UU per foot.
pub const METERS_PER_UU_UE1_UE2: f32 = 0.01905;
/// UT99 PS2 skeletal actors taller than 200 UU in mesh space.
pub const METERS_PER_UU_UT99_PS2_TALL: f32 = 0.0065;
/// 2 cm per UU.
pub const METERS_PER_UU_UE3: f32 = 0.02;
/// 1 cm per UU.
pub const METERS_PER_UU_UE45: f32 = 0.01;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportScaleMode {
    /// Use the asset's physical units and legacy mesh scale.
    #[default]
    Physical,
    /// Treat each raw coordinate unit as one centimetre.
    RawUu,
}

pub fn meters_per_uu_for_generation(generation: EngineGeneration) -> f32 {
    match generation {
        EngineGeneration::Ue1 | EngineGeneration::Ue2 => METERS_PER_UU_UE1_UE2,
        EngineGeneration::Ue3 => METERS_PER_UU_UE3,
        EngineGeneration::Ue4 | EngineGeneration::Ue5 => METERS_PER_UU_UE45,
    }
}

pub fn meters_per_uu_for_title(title: Option<Title>, raw_height_uu: f32) -> Option<f32> {
    Some(match title? {
        Title::Ut99Ps2 if raw_height_uu > 200.0 => METERS_PER_UU_UT99_PS2_TALL,
        Title::Unreal
        | Title::Ut99
        | Title::Ut99Dreamcast
        | Title::Ut99Ps2
        | Title::Ut2003
        | Title::Ut2004
        | Title::Uc1
        | Title::Uc2
        | Title::Unreal2 => METERS_PER_UU_UE1_UE2,
        Title::Ut3 | Title::Ut3Ps3 | Title::Ut3Xbox360 | Title::Udk => METERS_PER_UU_UE3,
        Title::Ut4 | Title::Ue5 => METERS_PER_UU_UE45,
    })
}

impl LegacyMeshPlacement {
    pub(crate) fn scale_axes(&self) -> [f32; 3] {
        self.scale.map(|s| {
            if s.is_finite() && s.abs() > 1e-6 {
                s
            } else {
                1.0
            }
        })
    }

    /// UE1 applies the per-axis scale in mesh space, before RotOrigin.
    pub(crate) fn scaled_offset(&self, point: [f32; 3]) -> [f32; 3] {
        let scale = self.scale_axes();
        std::array::from_fn(|i| (point[i] - self.origin[i]) * scale[i])
    }

    pub(crate) fn nonuniform(&self) -> bool {
        let [x, y, z] = self.scale_axes();
        x != y || y != z
    }
}

/// Average the axis magnitudes, ignoring mirroring and invalid placements.
pub fn effective_mesh_scale(placement: Option<&LegacyMeshPlacement>) -> f32 {
    let Some(p) = placement else { return 1.0 };
    let axes = p.scale.map(f32::abs);
    if axes.iter().all(|&a| a.is_finite() && a > 1e-4) {
        axes.iter().sum::<f32>() / 3.0
    } else {
        1.0
    }
}

pub fn gltf_scale_to_m(
    meters_per_uu: f32,
    placement: Option<&LegacyMeshPlacement>,
    mode: ExportScaleMode,
) -> f32 {
    match mode {
        ExportScaleMode::RawUu => METERS_PER_UU_UE45,
        ExportScaleMode::Physical => meters_per_uu.max(1e-6) * effective_mesh_scale(placement),
    }
}

pub fn fbx_scale_to_cm(
    meters_per_uu: f32,
    placement: Option<&LegacyMeshPlacement>,
    mode: ExportScaleMode,
) -> f32 {
    match mode {
        ExportScaleMode::RawUu => 1.0,
        ExportScaleMode::Physical => {
            (meters_per_uu.max(1e-6) * 100.0) * effective_mesh_scale(placement)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placement(scale: [f32; 3]) -> LegacyMeshPlacement {
        LegacyMeshPlacement {
            origin: [0.0; 3],
            rotation: [0; 3],
            scale,
        }
    }

    #[test]
    fn new_assets_default_to_centimetres() {
        use crate::ir::{IrLevel, IrSkeletalMesh};
        assert_eq!(
            IrSkeletalMesh::new("mesh").meters_per_uu,
            METERS_PER_UU_UE45
        );
        assert_eq!(IrLevel::new("level").meters_per_uu, METERS_PER_UU_UE45);
        assert_eq!(IrLevel::default().meters_per_uu, METERS_PER_UU_UE45);
    }

    #[test]
    fn generation_units() {
        use EngineGeneration::*;
        for (generation, expected) in [
            (Ue1, 0.01905),
            (Ue2, 0.01905),
            (Ue3, 0.02),
            (Ue4, 0.01),
            (Ue5, 0.01),
        ] {
            assert_eq!(meters_per_uu_for_generation(generation), expected);
        }
    }

    #[test]
    fn only_tall_ps2_actors_use_the_smaller_unit() {
        use Title::*;
        assert_eq!(meters_per_uu_for_title(None, 265.0), None);
        assert_eq!(
            meters_per_uu_for_title(Some(Ut99Ps2), 200.0),
            Some(METERS_PER_UU_UE1_UE2)
        );
        assert_eq!(
            meters_per_uu_for_title(Some(Ut99Ps2), 265.0),
            Some(METERS_PER_UU_UT99_PS2_TALL)
        );
        assert_eq!(
            meters_per_uu_for_title(Some(Ut99), 265.0),
            Some(METERS_PER_UU_UE1_UE2)
        );
    }

    #[test]
    fn placement_uses_absolute_scale_on_all_valid_axes() {
        assert_eq!(effective_mesh_scale(None), 1.0);
        for axes in [[1.0, 2.0, 3.0], [-1.0, 2.0, 3.0]] {
            assert_eq!(effective_mesh_scale(Some(&placement(axes))), 2.0);
        }
        for invalid in [0.0, 1e-4, f32::NAN, f32::INFINITY] {
            assert_eq!(
                effective_mesh_scale(Some(&placement([2.0, invalid, 2.0]))),
                1.0
            );
        }
    }

    #[test]
    fn export_units_agree_in_both_modes() {
        let p = placement([-2.0; 3]);
        for (mode, expected_m) in [
            (ExportScaleMode::Physical, 0.0381),
            (ExportScaleMode::RawUu, 0.01),
        ] {
            let m = gltf_scale_to_m(METERS_PER_UU_UE1_UE2, Some(&p), mode);
            let cm = fbx_scale_to_cm(METERS_PER_UU_UE1_UE2, Some(&p), mode);
            assert_eq!(m, expected_m);
            assert_eq!(cm, m * 100.0);
        }
    }
}
