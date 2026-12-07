// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Default skins for Unreal Championship 2 meshes.
//!
//! UC2 meshes carry no material reference: each character class names its
//! body and head meshes and their skins in code (`UCPawn.BodySkinStrings`,
//! `HeadSkinString`). This table holds those defaults, read from the game's
//! `UCPawn_*` classes, so a viewer or converter can show the mesh skinned.
//! Where several characters share a mesh, the one the mesh is named after
//! wins. Skins live in `T_CharacterSkins.utx` unless noted.
//!
//! Meshes with no skin in the game: `RWeapSkaarj` (one invisible triangle),
//! the camera rigs `Menu_CameraRig` and `20_Camera_Setup`, and the unused
//! `HUD_WpSwitch` and `Lynx`.

/// Texture packages, in the game's `Textures` folder, that hold the skins
/// for the meshes in `mesh_package` (a file name such as `K_Weapons.ukx`):
/// the character skins and effects (`T_FX`) for every package, plus the
/// one UC2 keeps for that kind of mesh.
pub fn skin_packages(mesh_package: &str) -> Vec<&'static str> {
    let stem = mesh_package
        .rsplit_once('.')
        .map_or(mesh_package, |(s, _)| s)
        .to_ascii_lowercase();
    let mut out = vec!["T_CharacterSkins.utx", "T_CinematicSkins.utx", "T_FX.utx"];
    out.extend_from_slice(match stem.as_str() {
        "k_weapons" => &["T_WeaponSkins.utx"][..],
        "k_pickups" => &["T_Pickups.utx"],
        "k_vehicles" => &["T_VehicleSkins.utx"],
        "k_crab" => &["T_LI_Meshskins.utx"],
        "k_liandri" => &["T_RaceMeshSkins.utx"],
        "k_environ" => &["T_NK_MeshSkins.utx", "T_NK_TechSkins.utx"],
        _ => &[],
    });
    out
}

/// (mesh, skins per material slot). Mesh names are lower case.
const SKINS: &[(&str, &[&str])] = &[
    // Human
    ("malcom_body", &["Malcom_body_shader"]),
    ("malcom_head", &["malcom_head_shader"]),
    ("sapphire_head", &["Sapphire_Head_PShd"]),
    // Juggernaut
    ("arclite_body", &["ArcLite_Body_PShd"]),
    ("arclite_head", &["ArcLite_Head_PShd"]),
    ("gorge_body", &["Gorge_Body_PShader"]),
    ("gorge_head", &["Gorge_Head_PShd"]),
    ("jackhammer_head", &["JackhammerHeadSpec"]),
    // Liandri
    ("raptor_body", &["LiandriBotA_Body_PShader"]),
    ("raptor_head", &["LiandriBotA_Head_EPShader"]),
    ("syzygy_head", &["SyzygyHeadEMM"]),
    ("devastation_body", &["LiandriBotB_Body_EPShader"]),
    ("devastation_head", &["LiandriBotB_Head_EPShader"]),
    (
        "securitybot1_body",
        &["SecurityBotV1BodyEMM", "SecurityBotV1Head_EMM"],
    ),
    ("securitybot1_head", &["SecurityBotV1Head_EMM"]),
    // Nakhti
    ("nm_body", &["NM_Body_Anubis_PShader"]),
    ("nm_head_anubis", &["NM_Head_Anubis_PShader"]),
    ("nk_merc_anubis_body", &["NK_Merc_Anubis_Body_Shader"]),
    ("nk_merc_anubis_head", &["NK_Merc_Anubis_Head_Shader"]),
    ("apophis_body", &["Apophis_Body_PShd"]),
    ("apophis_head", &["Apophis_Head_PShd"]),
    ("darius_head", &["ApophisDarius"]),
    ("ra_head", &["Ra_Head_PShd"]),
    ("hyena_body", &["NK_Merc_HyenaBodySpec"]),
    ("hyena_head", &["NK_Merc_HyenaHeadSpec"]),
    ("mirage_head", &["MirageHeadShader"]),
    ("sobek_body", &["NK_Merc_Sobek_Body_Shader"]),
    ("sobek_head", &["NK_Merc_Sobek_Head_Shader"]),
    ("nephtys_body", &["Nepthys_Body_PShd"]),
    ("nephtys_head", &["Nepthys_Head_PShd"]),
    ("memphis_head", &["Memphis_Head_PShd"]),
    ("nf_body", &["NF_Body_Shader_2sided_PS"]),
    ("nf_head_selket", &["Selkhet_Head_NoHelmet_Shd"]),
    ("ahket_head", &["NF_Head_Ahket_PShader"]),
    // Necris
    ("brock_body", &["Necris_Brock_Body_SD"]),
    ("brock_head", &["Necris_Brock_Head_PShd"]),
    ("judas_head", &["NecrisJudasHead"]),
    ("calypso_head", &["NecrisHeadSHader"]),
    ("lauren_body", &["NeF_Body_Lauren_Pshader"]),
    ("lauren_head", &["Necris_Female_Head_PShd"]),
    ("necris_female_body", &["NeF_Body_Lauren_Pshader"]),
    ("necris_female_head", &["Necris_Female_Head_PShd"]),
    ("lilith_body", &["Lilith_Body_PShd"]),
    ("lilith_head", &["Lilith_Head_PShd"]),
    ("selket_necris_body", &["Necris_Selket_Body_PShd"]),
    ("selket_necris_head", &["Necris_Selket_Head_PShd"]),
    // Skaarj
    ("torg_body", &["Skarrj_Torg_Body_SD"]),
    ("torg_head", &["Skarrj_Torg_Head_SD"]),
    ("garek_head", &["GarekHeadEMM"]),
    ("korig_head", &["KorigHeadSpec"]),
    ("kraag_body", &["KraagBodySpec", "Skarrj2_Pshader"]),
    ("kraag_head", &["KraagHeadSpec"]),
    ("szalor_body", &["Skarrj1_Pshader", "Skarrj2_Pshader"]),
    ("szalor_head", &["Skarrj1_Pshader"]),
    // Special
    ("raiden_body", &["Raiden_body_SD"]),
    ("raiden_head", &["Raiden_head_SD"]),
    // Nali (set in code, not by a character class)
    ("windstalker_body", &["Nali_Windstalker_PShd"]),
    ("windstalker_head", &["Nali_Windstalker_PShd"]),
    ("nali_slaughter_model", &["T_NaliSlaughterShader"]),
    // Skeletal head gibs. The shipped game spawns static `S_FX.*_headshot`
    // twins instead; these are those twins' materials.
    ("devastation_headgib", &["LiandriBotB_Head_EPShader"]),
    ("lauren_headgib", &["Necris_Female_Head_PShd"]),
    (
        "nf_selket_headgib",
        &[
            "Selkhet_Head_NoHelmet_Shd",
            "NF_Ahket_HeadGib_Sd",
            "NF_Ahket_HeadGib_Opac",
        ],
    ),
    (
        "nm_anubis_headgib",
        &["NM_Anubis_HeadGib_Sd", "NM_Anubis_HeadGib_Opac"],
    ),
    ("sk_headgib", &["Skarrj1_Pshader"]),
    // Effects (T_FX): the Iron Spirit combo shimmer, Raiden's lightning, the
    // Skaarj melee blades' energy.
    ("nf_ironspirit", &["Iron_Spirit_ADistort_PShd"]),
    ("k_male_iron_spirit", &["Iron_Spirit_ADistort_PShd"]),
    ("gorge_ironspirit", &["Iron_Spirit_ADistort_PShd"]),
    ("szalor_ironspirit", &["Iron_Spirit_ADistort_PShd"]),
    ("raiden_fx", &["FX_Beams_Raiden_Body_Shader"]),
    ("szalor_melee_blades", &["FX_SMTex_Skaarj_Melee_EPShd"]),
    ("torg_melee_blades", &["FX_SMTex_Skaarj_Melee_EPShd"]),
    // Small pickups (T_Pickups); the game draws their static-mesh twins.
    ("s_pu_adrenaline_small", &["T_PU_Adren_Small_shader"]),
    ("s_pu_health_small", &["T_PU_Health_EM"]),
    (
        "s_pu_shield_super",
        &["T_Pickups_Shield_Shader", "T_Pickups_Powerup_Invis_distort"],
    ),
    // Cinematics (T_CinematicSkins)
    ("sobekrider", &["Cine_Sobek_Body_Diffuse"]),
    ("sobekrider_head", &["Cine_Sobek_Head_Diffuse"]),
    ("nk_anubisrider", &["Cine_NK_Merc_Anubis_Body_Dif"]),
    ("nk_anubisrider_head", &["Cine_Anubis_Head_Diffuse"]),
];

/// The skin UC2 gives material slot `slot` of `mesh`, if the mesh is one of
/// its characters. Slots past the list reuse the last skin.
pub fn default_skin(mesh: &str, slot: usize) -> Option<&'static str> {
    let skins = default_skins(mesh)?;
    skins.get(slot).or(skins.last()).copied()
}

/// Every default skin of `mesh`, one per material slot.
pub fn default_skins(mesh: &str) -> Option<&'static [&'static str]> {
    let mesh = mesh.to_ascii_lowercase();
    SKINS.iter().find(|(m, _)| *m == mesh).map(|(_, s)| *s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookups_ignore_case_and_reuse_the_last_skin() {
        assert_eq!(default_skin("Malcom_Body", 0), Some("Malcom_body_shader"));
        assert_eq!(default_skin("Szalor_Body", 1), Some("Skarrj2_Pshader"));
        assert_eq!(default_skin("Liandri_Head", 0), None);
        assert_eq!(
            default_skin("Raptor_Head", 2),
            Some("LiandriBotA_Head_EPShader")
        );
    }

    #[test]
    fn weapons_look_in_the_weapon_skins_too() {
        assert_eq!(
            skin_packages("K_Weapons.ukx"),
            [
                "T_CharacterSkins.utx",
                "T_CinematicSkins.utx",
                "T_FX.utx",
                "T_WeaponSkins.utx"
            ]
        );
        assert_eq!(skin_packages("K_Male.ukx").len(), 3);
    }

    #[test]
    fn every_mesh_is_listed_once() {
        let mut names: Vec<_> = SKINS.iter().map(|(m, _)| *m).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(before, names.len());
        assert!(SKINS
            .iter()
            .all(|(m, s)| *m == m.to_ascii_lowercase() && !s.is_empty()));
    }
}
