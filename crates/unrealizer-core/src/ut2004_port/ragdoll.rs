// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

//! Pick a Karma ragdoll whose bones the port's skeleton has.
//!
//! On death `xPawn` builds the ragdoll named by the record's `Ragdoll=` (or
//! the species' default, e.g. `Male2`, `Bot2`) from `KarmaData/*.ka`. If the
//! mesh lacks one of its bones, the retail engine asserts in
//! `KInitSkeletonKarma` and the game closes. The `.ka` files are XML: each
//! `<ASSET id=..>` has one `<MODEL id="bone" geometry="shape">` per bone it
//! drives (shapes are `<GEOMETRY>` and may be shared, e.g. UC2 `armLower`).

use std::collections::HashSet;
use std::path::Path;

/// One ragdoll skeleton from `KarmaData`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ragdoll {
    pub name: String,
    /// `.ka` file it came from (empty when parsed from text).
    pub file: String,
    /// Bone names, lowercased.
    pub bones: Vec<String>,
}

impl Ragdoll {
    /// Whether an earlier build of package `pkg` wrote this ragdoll.
    pub(super) fn is_own_of(&self, pkg: &str) -> bool {
        self.name.eq_ignore_ascii_case(pkg) && self.file.eq_ignore_ascii_case(&format!("{pkg}.ka"))
    }
}

/// Every ragdoll asset in the `.ka` text.
pub fn parse_ka(text: &str) -> Vec<Ragdoll> {
    let mut out = Vec::new();
    for part in text.split("<ASSET ").skip(1) {
        let body = part.split("</ASSET>").next().unwrap_or(part);
        let Some(name) = attr(body, "id") else {
            continue;
        };
        let bones = body
            .split("<MODEL ")
            .skip(1)
            .filter_map(|g| attr(g, "id"))
            .map(|b| b.to_ascii_lowercase())
            .collect();
        out.push(Ragdoll {
            name,
            file: String::new(),
            bones,
        });
    }
    out
}

fn attr(tag: &str, key: &str) -> Option<String> {
    let head = tag.split('>').next()?;
    let at = head.find(&format!("{key}=\""))? + key.len() + 2;
    Some(head[at..].split('"').next()?.to_string())
}

/// Every ragdoll installed under `<ut2004_root>/KarmaData`.
pub fn installed(ut2004_root: &Path) -> Vec<Ragdoll> {
    let mut files: Vec<_> = std::fs::read_dir(ut2004_root.join("KarmaData"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("ka")))
        .collect();
    files.sort();
    files
        .iter()
        .filter_map(|p| {
            Some((
                p.file_name()?.to_string_lossy().into_owned(),
                std::fs::read(p).ok()?,
            ))
        })
        .flat_map(|(f, b)| {
            parse_ka(&String::from_utf8_lossy(&b))
                .into_iter()
                .map(move |r| Ragdoll {
                    file: f.clone(),
                    ..r
                })
        })
        .collect()
}

/// The first ragdoll in `prefer` (then any other, most bones first) whose
/// bones all exist on the mesh. Single-bone head-gib skeletons never count.
pub fn choose<'a>(
    ragdolls: &'a [Ragdoll],
    mesh_bones: &[String],
    prefer: &[&str],
) -> Option<&'a Ragdoll> {
    let have: HashSet<String> = mesh_bones.iter().map(|b| b.to_ascii_lowercase()).collect();
    let fits = |r: &&Ragdoll| r.bones.len() >= 6 && r.bones.iter().all(|b| have.contains(b));
    for p in prefer {
        if let Some(r) = ragdolls.iter().find(|r| r.name.eq_ignore_ascii_case(p)) {
            if fits(&r) {
                return Some(r);
            }
        }
    }
    ragdolls
        .iter()
        .filter(fits)
        .max_by_key(|r| (r.bones.len(), std::cmp::Reverse(r.name.clone())))
}

/// Bones of ragdoll `name` the mesh lacks (empty if it fits or is unknown).
pub fn missing(ragdolls: &[Ragdoll], mesh_bones: &[String], name: &str) -> Vec<String> {
    let have: HashSet<String> = mesh_bones.iter().map(|b| b.to_ascii_lowercase()).collect();
    ragdolls
        .iter()
        .find(|r| r.name.eq_ignore_ascii_case(name))
        .map(|r| {
            r.bones
                .iter()
                .filter(|b| !have.contains(*b))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KA: &str = r#"<KARMA><ASSET id="Male2" graphic="x">
<GEOMETRY id="limb"><PRIMITIVE id="p"/></GEOMETRY>
<MODEL id="Bip01 Head" geometry="limb"/>
<MODEL id="bip01 pelvis"/><MODEL id="bip01 spine"/><MODEL id="bip01 l calf"/>
<MODEL id="bip01 r calf"/><MODEL id="bip01 l thigh"/></ASSET>
<ASSET id="UT3Human"><MODEL id="b_hips"/><MODEL id="b_spine"/><MODEL id="b_head"/>
<MODEL id="b_neck"/><MODEL id="b_leftleg"/><MODEL id="b_rightleg"/></ASSET>
<ASSET id="Gib"><MODEL id="b_head"/></ASSET></KARMA>"#;

    #[test]
    fn parses_assets_and_bones() {
        let r = parse_ka(KA);
        assert_eq!(r.len(), 3);
        assert_eq!(r[0].name, "Male2");
        assert_eq!(r[0].bones[0], "bip01 head");
        assert_eq!(r[1].bones.len(), 6);
    }

    #[test]
    fn picks_a_ragdoll_the_mesh_can_drive() {
        let r = parse_ka(KA);
        let ut3: Vec<String> = [
            "b_Hips",
            "b_Spine",
            "b_Head",
            "b_Neck",
            "b_LeftLeg",
            "b_RightLeg",
            "b_Foo",
        ]
        .map(String::from)
        .to_vec();
        // The species default (Male2) does not fit a UT3 skeleton.
        assert_eq!(choose(&r, &ut3, &["Male2"]).unwrap().name, "UT3Human");
        let bip: Vec<String> = r[0].bones.clone();
        assert_eq!(choose(&r, &bip, &["Male2"]).unwrap().name, "Male2");
        assert!(choose(&r, &["x".into()], &[]).is_none());
    }
}
