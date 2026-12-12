// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UT2004 `.upl` (Unreal Player List) parser and hygiene validator.
//!
//! Enforces the retail 3369 / OldUnreal 3374 rules learned across all five
//! character ports:
//! - `Menu=` must be empty (`""`) or `"SP"` — any other value acts as a lock
//!   key on retail 3369 and hides the character behind a question mark.
//! - `DefaultName` must be unique case-insensitively within the pack and must
//!   not shadow stock UT2004 characters (otherwise UT2004 silently loads one
//!   record over the other).
//! - Required fields (`DefaultName`, `Mesh`, `BodySkin`, `FaceSkin`, `Portrait`,
//!   `Species`) must be non-empty.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlayerRecord {
    pub fields: Vec<(String, String)>,
}

impl PlayerRecord {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    pub fn name(&self) -> &str {
        self.get("DefaultName").unwrap_or("")
    }
    pub fn mesh(&self) -> Option<&str> {
        self.get("Mesh").filter(|s| !s.is_empty())
    }
    pub fn body_skin(&self) -> Option<&str> {
        self.get("BodySkin").filter(|s| !s.is_empty())
    }
    pub fn face_skin(&self) -> Option<&str> {
        self.get("FaceSkin").filter(|s| !s.is_empty())
    }
    pub fn portrait(&self) -> Option<&str> {
        self.get("Portrait").filter(|s| !s.is_empty())
    }
    pub fn species(&self) -> Option<&str> {
        self.get("Species").filter(|s| !s.is_empty())
    }
    pub fn menu(&self) -> Option<&str> {
        self.get("Menu")
    }
    pub fn ragdoll(&self) -> Option<&str> {
        self.get("Ragdoll").filter(|s| !s.is_empty())
    }
    pub fn voice(&self) -> Option<&str> {
        self.get("Voice").filter(|s| !s.is_empty())
    }
}

/// Parse every `Player=(...)` line from a `.upl` file's text, preserving quoted
/// values that contain commas (such as `Text="Name, Age: ..."`).
pub fn parse_upl(text: &str) -> Vec<PlayerRecord> {
    let mut records = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        let Some((lhs, rest)) = line.split_once('=') else {
            continue;
        };
        if !lhs.trim().eq_ignore_ascii_case("Player") {
            continue;
        }
        let body = rest.trim();
        let Some(inner) = body.strip_prefix('(').and_then(|s| s.strip_suffix(')')) else {
            continue;
        };
        let fields = split_kv_pairs(inner);
        if !fields.is_empty() {
            records.push(PlayerRecord { fields });
        }
    }
    records
}

fn split_kv_pairs(inner: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut in_quotes = false;
    let mut start = 0usize;
    let bytes = inner.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'"' => in_quotes = !in_quotes,
            b',' if !in_quotes => {
                push_pair(&mut out, &inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    push_pair(&mut out, &inner[start..]);
    out
}

fn push_pair(out: &mut Vec<(String, String)>, chunk: &str) {
    let chunk = chunk.trim();
    if chunk.is_empty() {
        return;
    }
    if let Some((k, v)) = chunk.split_once('=') {
        let key = k.trim().to_string();
        let val = v.trim();
        let val = val
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(val)
            .to_string();
        out.push((key, val));
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UplAudit {
    pub record_count: usize,
    pub menu_lock_errors: Vec<String>,
    pub missing_fields: Vec<String>,
    pub duplicate_names: Vec<String>,
    pub stock_collisions: Vec<String>,
}

impl UplAudit {
    pub fn is_clean(&self) -> bool {
        self.menu_lock_errors.is_empty()
            && self.missing_fields.is_empty()
            && self.duplicate_names.is_empty()
            && self.stock_collisions.is_empty()
    }
}

/// Validate `.upl` records against retail 3369 rules and an optional set of
/// lowercase stock `DefaultName`s.
pub fn audit_upl(records: &[PlayerRecord], stock_names_lower: &HashSet<String>) -> UplAudit {
    let mut menu_lock_errors = Vec::new();
    let mut missing_fields = Vec::new();
    let mut duplicate_names = Vec::new();
    let mut stock_collisions = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();

    for (idx, rec) in records.iter().enumerate() {
        let name = rec.name();
        let label = if name.is_empty() {
            format!("record #{idx}")
        } else {
            name.to_string()
        };

        for required in [
            "DefaultName",
            "Mesh",
            "BodySkin",
            "FaceSkin",
            "Portrait",
            "Species",
        ] {
            if rec.get(required).is_none_or(|v| v.trim().is_empty()) {
                missing_fields.push(format!("{label}: missing {required}"));
            }
        }

        if let Some(menu) = rec.menu() {
            if !menu.is_empty() && !menu.eq_ignore_ascii_case("SP") {
                menu_lock_errors.push(format!(
                    "{label}: Menu={menu:?} locks character behind '?' on retail 3369 (use Menu=\"\" or Menu=\"SP\")"
                ));
            }
        }

        if !name.is_empty() {
            let lower = name.to_ascii_lowercase();
            let count = seen.entry(lower.clone()).or_insert(0);
            *count += 1;
            if *count == 2 {
                duplicate_names.push(name.to_string());
            }
            if stock_names_lower.contains(&lower) {
                stock_collisions.push(format!(
                    "{name}: shadows stock UT2004 character (suffix e.g. {name}_UT3)"
                ));
            }
        }
    }

    UplAudit {
        record_count: records.len(),
        menu_lock_errors,
        missing_fields,
        duplicate_names,
        stock_collisions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_commas_and_flags_retail_menu_lock() {
        let text = r#"
[Public]
Player=(DefaultName="Malcolm",Mesh=HumanMaleA.MercMaleD,BodySkin=PlayerSkins.MercMaleDBodyA,FaceSkin=PlayerSkins.MercMaleDHeadA,Portrait=PlayerPictures.cMercMaleAD,Species=xGame.SPECIES_Merc,Text="Veteran, Champion",Menu="DUP")
Player=(DefaultName="Kana_UT3",Mesh=UT3Chars.Kana,BodySkin=UT3Mats.KanaBody,FaceSkin=UT3Mats.KanaHead,Portrait=UT3Tex.KanaP,Species=UT3Efforts.SpeciesUT3Human,Menu="")
"#;
        let recs = parse_upl(text);
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].get("Text"), Some("Veteran, Champion"));
        let stock: HashSet<String> = ["malcolm".into()].into_iter().collect();
        let audit = audit_upl(&recs, &stock);
        assert!(!audit.is_clean());
        assert_eq!(audit.menu_lock_errors.len(), 1);
        assert_eq!(audit.stock_collisions.len(), 1);
        assert!(audit.missing_fields.is_empty());
        assert!(audit.duplicate_names.is_empty());
    }
}
