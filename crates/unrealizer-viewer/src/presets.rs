// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Built-in showcase starter recipes bundled from `docs/recipes/examples/`.

use std::sync::OnceLock;

use unrealizer_core::recipe_file::{RecipeFile, RecipeKind};

#[derive(Debug, Clone)]
pub struct PresetEntry {
    pub id: &'static str,
    pub title: String,
    pub description: String,
    pub games: Vec<String>,
    pub json: &'static str,
}

const CHARACTER_SOURCES: &[(&str, &str)] = &[
    (
        "necris-valkyrie",
        include_str!("../../../docs/recipes/examples/necris-valkyrie.recipe.json"),
    ),
    (
        "iron-commander",
        include_str!("../../../docs/recipes/examples/iron-commander.recipe.json"),
    ),
    (
        "gold-corrupt-merc",
        include_str!("../../../docs/recipes/examples/gold-corrupt-merc.recipe.json"),
    ),
    (
        "cyber-merc-guard",
        include_str!("../../../docs/recipes/examples/cyber-merc-guard.recipe.json"),
    ),
    (
        "heavy-welder-bot",
        include_str!("../../../docs/recipes/examples/heavy-welder-bot.recipe.json"),
    ),
    (
        "krall-bio-mercenary",
        include_str!("../../../docs/recipes/examples/krall-bio-mercenary.recipe.json"),
    ),
];

const WEAPON_SOURCES: &[(&str, &str)] = &[
    // All six stock showcases combine UT99, UT2004, and UT3 assets.
    (
        "tri-era-sniper",
        include_str!("../../../docs/recipes/examples/tri-era-sniper.recipe.json"),
    ),
    (
        "stinger-rotary-minigun",
        include_str!("../../../docs/recipes/examples/stinger-rotary-minigun.recipe.json"),
    ),
    (
        "crimson-rocket-cannon",
        include_str!("../../../docs/recipes/examples/crimson-rocket-cannon.recipe.json"),
    ),
    (
        "plasma-rail-lance",
        include_str!("../../../docs/recipes/examples/plasma-rail-lance.recipe.json"),
    ),
    (
        "lightning-sniper-carbine",
        include_str!("../../../docs/recipes/examples/lightning-sniper-carbine.recipe.json"),
    ),
    (
        "tactical-assault-shock",
        include_str!("../../../docs/recipes/examples/tactical-assault-shock.recipe.json"),
    ),
];

fn build_entries(raw: &[(&'static str, &'static str)], expected: RecipeKind) -> Vec<PresetEntry> {
    raw.iter()
        .filter_map(|&(id, json)| {
            let file = RecipeFile::parse(json).ok()?;
            if file.kind != expected {
                return None;
            }
            Some(PresetEntry {
                id,
                title: if file.meta.title.is_empty() {
                    id.to_string()
                } else {
                    file.meta.title
                },
                description: file.meta.description,
                games: file.meta.games,
                json,
            })
        })
        .collect()
}

pub fn character_presets() -> &'static [PresetEntry] {
    static CACHE: OnceLock<Vec<PresetEntry>> = OnceLock::new();
    CACHE.get_or_init(|| build_entries(CHARACTER_SOURCES, RecipeKind::Character))
}

pub fn weapon_presets() -> &'static [PresetEntry] {
    static CACHE: OnceLock<Vec<PresetEntry>> = OnceLock::new();
    CACHE.get_or_init(|| build_entries(WEAPON_SOURCES, RecipeKind::Weapon))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_embedded_presets_parse_and_check_clean() {
        let chars = character_presets();
        assert_eq!(chars.len(), 6);
        for p in chars {
            let f = RecipeFile::parse(p.json).unwrap();
            assert_eq!(f.kind, RecipeKind::Character);
            assert!(f.check().is_empty(), "{}: {:?}", p.id, f.check());
            f.character().unwrap();
        }
        let weapons = weapon_presets();
        assert_eq!(weapons.len(), 6);
        for p in weapons {
            let f = RecipeFile::parse(p.json).unwrap();
            assert_eq!(f.kind, RecipeKind::Weapon);
            assert!(f.check().is_empty(), "{}: {:?}", p.id, f.check());
            f.weapon().unwrap();
        }
    }
}
