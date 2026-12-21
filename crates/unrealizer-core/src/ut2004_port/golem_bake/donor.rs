// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Golem clips store each bone's change from the bind pose of the skeleton
//! they were animated on. Another family's clips played straight on a story
//! character add those changes to a different resting pose: Aida's arms rest
//! straight and MercFem's rest bent, so a borrowed two-handed aim splays.
//! The companion file names the hierarchy it was made for; swap its bind in.
use super::*;
use crate::ir::IrSkeleton;
use crate::ut2004_port::pose::{len, qrot};
use std::collections::HashSet;

/// Names of the clips the character has without the donor's `companion` file,
/// which may also be among `paths`.
pub(super) fn own_clips(paths: &[PathBuf], companion: &Path) -> Result<HashSet<String>> {
    let donor = companion.canonicalize()?;
    let mut names = HashSet::new();
    for path in paths {
        if path.canonicalize().is_ok_and(|p| p == donor) {
            continue;
        }
        if !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("gem"))
        {
            continue;
        }
        let raw = std::fs::read(path)?;
        names.extend(clip_names(&GolemFile::parse(&raw)?));
    }
    Ok(names)
}

fn clip_names<'a>(file: &'a GolemFile<'_>) -> impl Iterator<Item = String> + 'a {
    file.objects
        .iter()
        .filter(|o| o.class_name == "GemBoneFrames")
        .map(|o| o.name.to_ascii_lowercase())
}

/// Bone name without its skeleton prefix (`Bip01 L Calf` -> `l calf`). The
/// reader has already renamed our weapon bone, not the donor's.
fn part(name: &str) -> String {
    let part = name
        .split_once(' ')
        .map_or(name, |(_, s)| s)
        .to_ascii_lowercase();
    if part == "handpointr01" {
        "bone_weapon".into()
    } else {
        part
    }
}

/// The skeleton a shared clip file was animated on. It is imported by name
/// (`MercFemLightHierarchy`) from a body in a sibling folder.
fn authored_skeleton(file: &GolemFile<'_>, companion: &Path) -> Result<Option<IrSkeleton>> {
    if let Some(skeleton) = file.hierarchy(None)? {
        return Ok(Some(skeleton));
    }
    let dir = companion.parent().unwrap_or(Path::new("."));
    for name in file.imported_by_class("GemBoneHierarchy") {
        let stem = name.strip_suffix("Hierarchy").unwrap_or(&name);
        let folder = stem.strip_suffix("Body").unwrap_or(stem);
        // Human bodies are `<X>Body.gem`, Skaarj ones plain `<X>.gem`.
        for body in [format!("{folder}Body.gem"), format!("{folder}.gem")] {
            for path in [dir.join(&body), dir.join("..").join(folder).join(&body)] {
                if let Ok(raw) = std::fs::read(path) {
                    if let Some(skeleton) = GolemFile::parse(&raw)?.hierarchy(Some(&name))? {
                        return Ok(Some(skeleton));
                    }
                }
            }
        }
    }
    Ok(None)
}

/// Play the donor's poses, not its changes, on this character's skeleton.
/// False when the donor's own skeleton cannot be found.
pub(super) fn rebase(
    ch: &mut IrCharacter,
    companion: &Path,
    own: &HashSet<String>,
) -> Result<bool> {
    let raw = std::fs::read(companion)?;
    let file = GolemFile::parse(&raw)?;
    let Some(donor) = authored_skeleton(&file, companion)? else {
        return Ok(false);
    };
    let borrowed: HashSet<String> = clip_names(&file).filter(|n| !own.contains(n)).collect();
    rebase_clips(&ch.skeleton, &mut ch.animations, &donor, &borrowed);
    Ok(true)
}

fn is_core_biped(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.starts_with("bip01") || part(name) == "bone_weapon"
}

fn parent_part(skeleton: &IrSkeleton, bone_idx: usize) -> Option<String> {
    let parent = skeleton.bones.get(bone_idx)?.parent;
    if parent < 0 {
        return None;
    }
    skeleton.bones.get(parent as usize).map(|p| part(&p.name))
}

fn rebase_clips(
    skeleton: &IrSkeleton,
    clips: &mut [IrAnimSequence],
    donor: &IrSkeleton,
    borrowed: &HashSet<String>,
) {
    // Hip travel is in the donor's units; the legs say how big they are.
    let leg = |s: &IrSkeleton| -> f32 {
        s.bones
            .iter()
            .filter(|b| matches!(part(&b.name).as_str(), "l calf" | "l foot"))
            .map(|b| len(b.bind_translation))
            .sum()
    };
    let (ours, theirs) = (leg(skeleton), leg(donor));
    let size = if ours > 0. && theirs > 0. {
        ours / theirs
    } else {
        1.
    };
    let turns: Vec<Option<(V3, Q)>> = skeleton
        .bones
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let core = i == 0 || is_core_biped(&b.name);
            let our_parent = parent_part(skeleton, i);
            let d = donor
                .bones
                .iter()
                .enumerate()
                .find(|&(di, d)| {
                    part(&d.name) == part(&b.name)
                        && (core || parent_part(donor, di) == our_parent)
                })
                .map(|(_, d)| d)
                .or_else(|| donor.bones.first().filter(|_| i == 0))?;
            Some((
                b.bind_translation,
                qmul(d.bind_rotation, qconj(b.bind_rotation)),
            ))
        })
        .collect();
    for seq in clips
        .iter_mut()
        .filter(|s| borrowed.contains(&s.name.to_ascii_lowercase()))
    {
        // Drop tracks on non-biped accessory bones that collided by generic name
        // (e.g. Isaak's `Specs02 -> Bone01` vs Armor's unrelated `Bone01`).
        seq.tracks.retain(|t| {
            let Some(b) = skeleton.bones.get(t.bone) else {
                return false;
            };
            t.bone == 0 || is_core_biped(&b.name) || turns.get(t.bone).copied().flatten().is_some()
        });
        for t in &mut seq.tracks {
            let Some((rest, turn)) = turns.get(t.bone).copied().flatten() else {
                continue;
            };
            for q in &mut t.rotations {
                *q = qmul(turn, *q);
            }
            for p in &mut t.translations {
                *p = add(rest, scale(qrot(turn, sub(*p, rest)), size));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{IrBone, IrBoneTrack};
    use crate::ut2004_port::pose::rotator_quat;

    #[test]
    fn borrowed_clips_keep_the_donor_pose_and_scale_its_travel() {
        let rot = |pitch| rotator_quat([pitch, 0, 0]);
        let rig = |pitch, size: f32| {
            let mut s = IrSkeleton::new();
            let mut root = IrBone::new("Bip01", -1);
            root.bind_rotation = rot(pitch);
            s.add_bone(root);
            let mut calf = IrBone::new("Bip01 L Calf", 0);
            calf.bind_translation = [size, 0., 0.];
            s.add_bone(calf);
            s
        };
        let (own, donor) = (rig(0, 6.), rig(8192, 3.));
        // As the reader leaves it: the stored change applied to our own bind.
        let change = rot(4096);
        let clip = |name: &str| {
            let mut s = IrAnimSequence::new(name);
            s.tracks.push(IrBoneTrack {
                bone: 0,
                times: vec![0.],
                rotations: vec![qmul(own.bones[0].bind_rotation, change)],
                translations: vec![[0., 0., 1.]],
                scales: vec![],
            });
            s
        };
        let mut clips = [clip("Aim"), clip("Own")];
        let before = clips[1].tracks[0].clone();
        rebase_clips(&own, &mut clips, &donor, &HashSet::from(["aim".into()]));
        let t = &clips[0].tracks[0];
        let want = qmul(donor.bones[0].bind_rotation, change);
        let dot: f32 = (0..4).map(|i| t.rotations[0][i] * want[i]).sum();
        assert!(dot.abs() > 0.99999);
        assert!((len(t.translations[0]) - 2.).abs() < 1e-5);
        assert_eq!(clips[1].tracks[0].rotations, before.rotations);
        assert_eq!(clips[1].tracks[0].translations, before.translations);
    }

    #[test]
    fn accessory_bone_with_different_parent_is_not_driven_by_donor() {
        let rot = |pitch| rotator_quat([pitch, 0, 0]);
        let mut own = IrSkeleton::new();
        own.add_bone(IrBone::new("Bip01", -1));
        own.add_bone(IrBone::new("Specs02", 0));
        let mut own_b1 = IrBone::new("Bone01", 1);
        own_b1.bind_rotation = rot(0);
        own.add_bone(own_b1);

        let mut donor = IrSkeleton::new();
        donor.add_bone(IrBone::new("Bip01", -1));
        donor.add_bone(IrBone::new("Bip01 Spine", 0));
        let mut donor_b1 = IrBone::new("Bone01", 1);
        donor_b1.bind_rotation = rot(32768);
        donor.add_bone(donor_b1);

        let mut borrowed_clip = IrAnimSequence::new("RunF");
        borrowed_clip.tracks.push(IrBoneTrack {
            bone: 2,
            times: vec![0.],
            rotations: vec![rot(4096)],
            translations: vec![[0., 0., 0.]],
            scales: vec![],
        });
        let mut clips = [borrowed_clip];
        rebase_clips(&own, &mut clips, &donor, &HashSet::from(["runf".into()]));
        assert!(
            clips[0].tracks.is_empty(),
            "unrelated donor Bone01 track must be stripped from borrowed clips"
        );
    }
}
