// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Which brush textures a game install has, so the Map Builder can warn
//! when a typed texture name is not one of them.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::assets::common::export_class_name;
use crate::package::Package;

use super::{ItemKind, MapProject};

/// Texture names in one install's `Textures` folder, lower case.
#[derive(Debug, Clone, Default)]
pub struct TextureIndex {
    /// Object name -> packages (file stems, lower case) that hold it.
    names: HashMap<String, HashSet<String>>,
    /// Object names as the game spells them, for suggestions.
    spelled: Vec<String>,
}

/// What the index says about a typed texture name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextureCheck {
    Known,
    /// Not in the game's textures. Carries a close name, if there is one.
    Unknown {
        suggestion: Option<String>,
    },
}

/// Export classes in a `.utx` that cannot go on a brush face.
const NOT_A_SURFACE: [&str; 4] = ["package", "palette", "font", "sound"];

impl TextureIndex {
    /// Read the export tables of every `.utx` in `<root>/Textures`.
    /// Packages that fail to open are skipped.
    pub fn scan(root: &Path) -> Self {
        let mut index = TextureIndex::default();
        let Ok(dir) = std::fs::read_dir(root.join("Textures")) else {
            return index;
        };
        let mut files: Vec<_> = dir
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("utx")))
            .collect();
        files.sort();
        for path in files {
            let Ok((pkg, _)) = Package::open(&path) else {
                continue;
            };
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            for e in &pkg.exports {
                let class = export_class_name(&pkg, e);
                if NOT_A_SURFACE.iter().any(|c| class.eq_ignore_ascii_case(c)) {
                    continue;
                }
                index.add(&stem, &e.object_name);
            }
        }
        index
    }

    /// Add one texture (for tests and callers with their own list).
    pub fn add(&mut self, package: &str, name: &str) {
        let key = name.to_ascii_lowercase();
        let packages = self.names.entry(key).or_default();
        if packages.is_empty() {
            self.spelled.push(name.to_string());
        }
        packages.insert(package.to_ascii_lowercase());
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Check a name as typed: `Wal2`, `GenFluid.Wal2` or
    /// `GenFluid.Group.Wal2`. Case does not matter.
    pub fn check(&self, typed: &str) -> TextureCheck {
        let typed = typed.trim();
        // Engine.u (in System, not Textures) holds DefaultTexture and friends.
        if typed.to_ascii_lowercase().starts_with("engine.") {
            return TextureCheck::Known;
        }
        let mut parts = typed.split('.');
        let first = parts.next().unwrap_or_default().to_ascii_lowercase();
        let last = typed.rsplit('.').next().unwrap_or_default();
        let known = self
            .names
            .get(&last.to_ascii_lowercase())
            .is_some_and(|pkgs| !typed.contains('.') || pkgs.contains(&first));
        if known {
            return TextureCheck::Known;
        }
        TextureCheck::Unknown {
            suggestion: self.closest(last),
        }
    }

    /// The indexed name nearest to `name`, if it is only a typo away.
    fn closest(&self, name: &str) -> Option<String> {
        let lower = name.to_ascii_lowercase();
        let limit = (lower.chars().count() / 3).clamp(1, 3);
        self.spelled
            .iter()
            .map(|s| (edit_distance(&lower, &s.to_ascii_lowercase()), s))
            .filter(|(d, _)| *d <= limit)
            .min_by_key(|(d, s)| (*d, s.len()))
            .map(|(_, s)| s.clone())
    }
}

/// One line per brush whose typed texture the game does not have.
pub fn unknown_textures(project: &MapProject, index: &TextureIndex) -> Vec<String> {
    let game = project.game.label();
    let mut out = Vec::new();
    for (i, item) in project.items.iter().enumerate() {
        let ItemKind::Brush {
            texture: Some(name),
            ..
        } = &item.kind
        else {
            continue;
        };
        if let TextureCheck::Unknown { suggestion } = index.check(name) {
            let who = if item.label.trim().is_empty() {
                format!("Item {}", i + 1)
            } else {
                item.label.clone()
            };
            let hint = suggestion
                .map(|s| format!(" Did you mean {s}?"))
                .unwrap_or_default();
            out.push(format!(
                "{who}: {game} has no texture named {name}, so UnrealEd will use its default.{hint}"
            ));
        }
    }
    out
}

/// Levenshtein distance over chars.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(ca != *cb))
                .min(prev[j + 1] + 1)
                .min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> TextureIndex {
        let mut ix = TextureIndex::default();
        ix.add("GenFluid", "Wal2");
        ix.add("Starship", "Wal2");
        ix.add("UT2004Weapons", "FlakTex0");
        ix
    }

    #[test]
    fn known_names_match_with_or_without_package() {
        let ix = index();
        for typed in [
            "Wal2",
            "wal2",
            " Wal2 ",
            "GenFluid.Wal2",
            "starship.Base.wal2",
        ] {
            assert_eq!(ix.check(typed), TextureCheck::Known, "{typed}");
        }
    }

    #[test]
    fn unknown_names_suggest_a_close_one() {
        let ix = index();
        assert_eq!(
            ix.check("Wall2"),
            TextureCheck::Unknown {
                suggestion: Some("Wal2".into())
            }
        );
        assert_eq!(
            ix.check("Nothing.Wal2"),
            TextureCheck::Unknown {
                suggestion: Some("Wal2".into())
            }
        );
        assert_eq!(
            ix.check("Brick"),
            TextureCheck::Unknown { suggestion: None }
        );
    }

    #[test]
    fn scan_reads_textures_and_skips_palettes() {
        use crate::package::fixtures::minimal_ue3_package;
        let root = std::env::temp_dir().join(format!("unz-texindex-{}", std::process::id()));
        let dir = root.join("Textures");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("Walls.utx"),
            minimal_ue3_package(512, "Texture2D", "Brick1"),
        )
        .unwrap();
        std::fs::write(
            dir.join("Pal.utx"),
            minimal_ue3_package(512, "Palette", "PalA"),
        )
        .unwrap();
        std::fs::write(dir.join("Broken.utx"), b"not a package").unwrap();
        let ix = TextureIndex::scan(&root);
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(ix.check("Walls.Brick1"), TextureCheck::Known);
        assert!(matches!(ix.check("PalA"), TextureCheck::Unknown { .. }));
    }

    #[test]
    fn unknown_textures_names_the_brush() {
        let mut project = MapProject::starter("DM-T", super::super::TargetGame::Ut99);
        let before = unknown_textures(&project, &index()).len();
        let mut item = project.items[0].clone();
        item.label = "Floor".into();
        item.kind = ItemKind::Brush {
            shape: super::super::BrushShape::Box {
                x: 64.0,
                y: 64.0,
                z: 64.0,
            },
            csg: super::super::Csg::Add,
            texture: Some("Wall2".into()),
        };
        project.items.push(item);
        let lines = unknown_textures(&project, &index());
        assert_eq!(lines.len(), before + 1);
        assert_eq!(
            lines.last().unwrap(),
            "Floor: UT99 has no texture named Wall2, so UnrealEd will use its default. Did you mean Wal2?"
        );
    }

    #[test]
    fn scan_of_a_missing_folder_is_empty() {
        assert!(TextureIndex::scan(Path::new("/no/such/game")).is_empty());
    }
}
