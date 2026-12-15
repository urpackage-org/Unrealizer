// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Cross-engine (UE1–UE5) canonical bone classification, twist/roll metadata,
//! and L/R-hemisphere-guarded hierarchical bone collapse.

use std::collections::{HashMap, HashSet};

use crate::ir::IrSkeleton;
use crate::mixer::rig::{tokenize, CanonicalBone, RigMap};

use super::convention::{is_standard_topo, safe_ancestors, safe_topo_order};

/// Lateral body hemisphere of a bone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BodySide {
    Left,
    Right,
    Center,
}

/// Limb roll / twist helper role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TwistRole {
    UpperArmRoll,
    ForearmRoll,
    ThighRoll,
    CalfRoll,
}

/// Complete mapping from every source skeleton bone to a target skeleton bone,
/// preserving canonical classifications, lateral hemisphere, and roll/twist roles.
#[derive(Debug, Clone)]
pub struct BoneCollapseMap {
    /// Target bone index in `dst_skel` for every bone in `src_skel`.
    pub src_to_dst: Vec<usize>,
    /// Primary canonical landmark of each source bone (`None` for helpers,
    /// fingers, twist/roll, IK, corrective, cloth, or virtual roots).
    pub src_canonical: Vec<Option<CanonicalBone>>,
    /// Primary canonical landmark of each target bone.
    pub dst_canonical: Vec<Option<CanonicalBone>>,
    /// Lateral body side of every source bone.
    pub src_side: Vec<BodySide>,
    /// Lateral body side of every target bone.
    pub dst_side: Vec<BodySide>,
    /// Twist/roll role of every source bone, when applicable.
    pub src_twist: Vec<Option<TwistRole>>,
    /// Twist/roll role of every target bone, when applicable.
    pub dst_twist: Vec<Option<TwistRole>>,
    /// Resolved landmark map for `src_skel`.
    pub src_rig: RigMap,
    /// Resolved landmark map for `dst_skel`.
    pub dst_rig: RigMap,
}

impl BoneCollapseMap {
    /// Target bone index corresponding to `src_bone`.
    #[inline]
    pub fn map_bone(&self, src_bone: usize) -> Option<usize> {
        self.src_to_dst
            .get(src_bone)
            .copied()
            .filter(|&d| d < self.dst_canonical.len())
    }

    /// Canonical landmark for `src_bone` (directly, or via its collapsed target).
    #[inline]
    pub fn collapsed_canonical(&self, src_bone: usize) -> Option<CanonicalBone> {
        self.src_canonical
            .get(src_bone)
            .copied()
            .flatten()
            .or_else(|| {
                self.map_bone(src_bone)
                    .and_then(|d| self.dst_canonical.get(d).copied().flatten())
            })
    }

    /// Number of extra source bones folded many-to-one onto target bones
    /// (`src_bones - unique_mapped_dst_bones`).
    pub fn folded_bone_count(&self) -> usize {
        if self.src_to_dst.is_empty() || self.dst_canonical.is_empty() {
            return 0;
        }
        let unique: HashSet<usize> = self.src_to_dst.iter().copied().collect();
        self.src_to_dst.len().saturating_sub(unique.len())
    }

    /// Look up a target roll/twist bone matching `(role, side)`.
    pub fn dst_roll_bone(&self, role: TwistRole, side: BodySide) -> Option<usize> {
        self.dst_twist
            .iter()
            .zip(&self.dst_side)
            .position(|(&tr, &sd)| tr == Some(role) && sd == side)
    }
}

/// Build a [`BoneCollapseMap`] from `src_skel` onto `dst_skel`.
///
/// Matches primary landmarks across UE1, UE2 (`Bip01 *`, `nf_b_*`, `sk_b_*`,
/// `K_Nali`, `Merc *`, `NeBan *`), UE3 (`b_*`, `b_*ArmRoll`, `b_*LegCannon`),
/// UE4, and UE5 (`spine_04..05`, `twist_*`, `ik_*`, `metacarpal_*`,
/// `corrective_*`, `nf_b_*`), then walks ancestors for unmapped bones with
/// strict L/R hemisphere protection so a left bone never collapses onto a right
/// bone or vice versa.
pub fn build_collapse_map(src_skel: &IrSkeleton, dst_skel: &IrSkeleton) -> BoneCollapseMap {
    let src_info = classify_skeleton(src_skel);
    let dst_info = classify_skeleton(dst_skel);

    let n_src = src_skel.bones.len();
    let n_dst = dst_skel.bones.len();
    if n_dst == 0 {
        return BoneCollapseMap {
            src_to_dst: vec![0; n_src],
            src_canonical: src_info.own_canonical,
            dst_canonical: dst_info.own_canonical,
            src_side: src_info.side,
            dst_side: dst_info.side,
            src_twist: src_info.twist,
            dst_twist: dst_info.twist,
            src_rig: src_info.rig,
            dst_rig: dst_info.rig,
        };
    }

    let mut dst_by_name: HashMap<String, usize> = HashMap::with_capacity(n_dst);
    for (i, bone) in dst_skel.bones.iter().enumerate() {
        dst_by_name
            .entry(bone.name.trim().to_ascii_lowercase())
            .or_insert(i);
    }

    let mut mapped: Vec<Option<usize>> = vec![None; n_src];

    // Pass 1: exact normalized name match (preserving roll/accessory bones when both rigs share them)
    // and primary canonical landmark match.
    for (sb, slot) in mapped.iter_mut().enumerate() {
        let s_side = src_info.side[sb];
        let name_key = src_skel.bones[sb].name.trim().to_ascii_lowercase();
        if let Some(&db) = dst_by_name.get(&name_key) {
            if sides_compatible(s_side, dst_info.side[db]) {
                *slot = Some(db);
                continue;
            }
        }
        if let Some(canon) = src_info.own_canonical[sb] {
            if let Some(db) = find_dst_canonical_with_guard(&dst_info, canon, s_side) {
                *slot = Some(db);
            }
        } else if let Some(role) = src_info.twist[sb] {
            if s_side != BodySide::Center {
                if let Some(db) = dst_info
                    .twist
                    .iter()
                    .zip(&dst_info.side)
                    .position(|(&tr, &sd)| tr == Some(role) && sd == s_side)
                {
                    *slot = Some(db);
                }
            }
        }
    }

    // Pass 1b: proportionally pair intermediate spine links (e.g. `spine_02`/`spine_03`
    // -> `Bip01 Spine1`) so multi-bone spine twist is never dumped onto one joint.
    let src_sp_len = src_info.spine_bones.len();
    let dst_sp_len = dst_info.spine_bones.len();
    if src_sp_len >= 3 && dst_sp_len >= 3 {
        for (i, &sb) in src_info
            .spine_bones
            .iter()
            .enumerate()
            .take(src_sp_len - 1)
            .skip(1)
        {
            if mapped[sb].is_none() {
                let d_pos = (i * (dst_sp_len - 1) + (src_sp_len - 1) / 2) / (src_sp_len - 1);
                let db = dst_info.spine_bones[d_pos.min(dst_sp_len - 1)];
                if sides_compatible(src_info.side[sb], dst_info.side[db]) {
                    mapped[sb] = Some(db);
                }
            }
        }
    }

    // Pass 2: unmapped bones (twist, finger, metacarpal, cloth, IK, corrective, props).
    // Process in topological order so parents are already resolved when possible.
    let (src_order, _) = safe_topo_order(src_skel);
    let fallback_center = dst_info
        .rig
        .landmarks
        .get(&CanonicalBone::Pelvis)
        .copied()
        .or_else(|| dst_info.side.iter().position(|&s| s == BodySide::Center))
        .unwrap_or(0);

    for &sb in &src_order {
        if mapped[sb].is_some() {
            continue;
        }
        let s_side = src_info.side[sb];
        let s_name = &src_skel.bones[sb].name;

        // First look up the source parent chain for the nearest compatible mapped ancestor.
        let mut chosen: Option<usize> = None;
        for anc in safe_ancestors(src_skel, sb) {
            let Some(db) = mapped[anc] else {
                continue;
            };
            if !sides_compatible(s_side, dst_info.side[db]) {
                continue;
            }
            // If this is a sided helper/IK/corrective bone whose ancestor walk only hit
            // an un-sided torso/root bone, prefer a landmark inferred from its name first
            // (e.g. `ik_hand_l` parented under `ik_hand_root -> root` maps to `Hand`, not `root`).
            let anc_is_sided_limb = dst_info.side[db] != BodySide::Center;
            if s_side != BodySide::Center && !anc_is_sided_limb {
                if let Some(inferred) = infer_helper_landmark(s_name, s_side) {
                    if let Some(hint_db) =
                        find_dst_canonical_with_guard(&dst_info, inferred, s_side)
                    {
                        chosen = Some(hint_db);
                        break;
                    }
                }
            }
            chosen = Some(db);
            break;
        }

        if chosen.is_none() {
            if let Some(inferred) = infer_helper_landmark(s_name, s_side) {
                chosen = find_dst_canonical_with_guard(&dst_info, inferred, s_side);
            }
        }

        if chosen.is_none() && s_side != BodySide::Center {
            chosen = dst_info
                .side
                .iter()
                .position(|&sd| sd == s_side)
                .or(Some(fallback_center));
        }

        let db = chosen.unwrap_or(fallback_center);
        // Final hard L/R hemisphere invariant check.
        let final_db = if sides_compatible(s_side, dst_info.side[db]) {
            db
        } else {
            dst_info
                .side
                .iter()
                .position(|&sd| sd == BodySide::Center || sd == s_side)
                .unwrap_or(fallback_center)
        };
        mapped[sb] = Some(final_db);
    }

    let src_to_dst = mapped
        .into_iter()
        .map(|o| o.unwrap_or(fallback_center).min(n_dst - 1))
        .collect();

    BoneCollapseMap {
        src_to_dst,
        src_canonical: src_info.own_canonical,
        dst_canonical: dst_info.own_canonical,
        src_side: src_info.side,
        dst_side: dst_info.side,
        src_twist: src_info.twist,
        dst_twist: dst_info.twist,
        src_rig: src_info.rig,
        dst_rig: dst_info.rig,
    }
}

/// Return true when collapsing a source bone of side `src` onto a target bone of
/// side `dst` does not cross between Left and Right hemispheres.
#[inline]
pub(crate) fn sides_compatible(src: BodySide, dst: BodySide) -> bool {
    !matches!(
        (src, dst),
        (BodySide::Left, BodySide::Right) | (BodySide::Right, BodySide::Left)
    )
}

/// Classify a bone's lateral body hemisphere (`Left`, `Right`, or `Center`)
/// across UE1–UE5 naming conventions.
pub fn classify_body_side(name: &str) -> BodySide {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return BodySide::Center;
    }
    let tokens = tokenize(name);
    let raw_toks: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();

    let mut has_l = false;
    let mut has_r = false;

    for tok in &tokens {
        match tok.as_str() {
            "l" | "left" => has_l = true,
            "r" | "right" => has_r = true,
            _ => {}
        }
    }

    for &rt in &raw_toks {
        if matches!(
            rt,
            "armal" | "armbl" | "legl" | "footl" | "handl" | "claviclel" | "thighl" | "calfl"
        ) {
            has_l = true;
        } else if matches!(
            rt,
            "armar" | "armbr" | "legr" | "footr" | "handr" | "clavicler" | "thighr" | "calfr"
        ) {
            has_r = true;
        } else if let Some(rest) = rt.strip_prefix('l') {
            if is_glued_side_stem(rest) {
                has_l = true;
            }
        } else if let Some(rest) = rt.strip_prefix('r') {
            if is_glued_side_stem(rest) {
                has_r = true;
            }
        }
    }

    if lower.starts_with("l_")
        || lower.ends_with("_l")
        || lower.contains("_l_")
        || lower.ends_with(".l")
    {
        has_l = true;
    }
    if lower.starts_with("r_")
        || lower.ends_with("_r")
        || lower.contains("_r_")
        || lower.ends_with(".r")
    {
        has_r = true;
    }

    match (has_l, has_r) {
        (true, false) => BodySide::Left,
        (false, true) => BodySide::Right,
        _ => BodySide::Center,
    }
}

fn is_glued_side_stem(rest: &str) -> bool {
    [
        "hand", "forearm", "upperarm", "uparm", "arm", "farm", "clavicle", "clav", "shoulder",
        "thigh", "calf", "foot", "toe", "leg", "ankle", "wrist", "elbow", "knee", "finger",
        "thumb", "index", "middle", "ring", "pinky", "twist", "roll", "bicep",
    ]
    .iter()
    .any(|stem| rest.starts_with(stem))
}

struct ClassifiedSkeleton {
    rig: RigMap,
    own_canonical: Vec<Option<CanonicalBone>>,
    side: Vec<BodySide>,
    twist: Vec<Option<TwistRole>>,
    spine_bones: Vec<usize>,
}

/// Collect ordered primary spine chain from `Spine` through intermediate spine
/// links to `Chest` for `skel`.
pub(crate) fn extract_spine_chain(
    skel: &IrSkeleton,
    collapse: &BoneCollapseMap,
    is_dst: bool,
) -> Vec<usize> {
    let rig = if is_dst {
        &collapse.dst_rig
    } else {
        &collapse.src_rig
    };
    let (Some(&sp0), Some(&ch)) = (
        rig.landmarks.get(&CanonicalBone::Spine),
        rig.landmarks.get(&CanonicalBone::Chest),
    ) else {
        return rig
            .landmarks
            .get(&CanonicalBone::Spine)
            .or_else(|| rig.landmarks.get(&CanonicalBone::Chest))
            .copied()
            .into_iter()
            .collect();
    };
    if sp0 == ch {
        return vec![sp0];
    }
    let mut rev = vec![ch];
    let mut cur = ch;
    let mut steps = 0usize;
    while let Some(p) = (skel.bones[cur].parent >= 0).then_some(skel.bones[cur].parent as usize) {
        if p >= skel.bones.len() || rev.contains(&p) || steps > skel.bones.len() {
            break;
        }
        rev.push(p);
        if p == sp0 {
            rev.reverse();
            return rev;
        }
        cur = p;
        steps += 1;
    }
    vec![sp0, ch]
}

fn find_dst_canonical_with_guard(
    dst: &ClassifiedSkeleton,
    canon: CanonicalBone,
    src_side: BodySide,
) -> Option<usize> {
    let mut cur = Some(canon);
    while let Some(c) = cur {
        if let Some(&db) = dst.rig.landmarks.get(&c) {
            if sides_compatible(src_side, dst.side[db]) {
                return Some(db);
            }
        }
        cur = c.parent();
    }
    None
}

fn classify_skeleton(skel: &IrSkeleton) -> ClassifiedSkeleton {
    let n = skel.bones.len();
    let (order, safe_parents) = safe_topo_order(skel);
    let mut depth = vec![0usize; n];
    for &i in &order {
        if let Some(p) = safe_parents[i] {
            depth[i] = depth[p] + 1;
        }
    }

    let side: Vec<BodySide> = skel
        .bones
        .iter()
        .map(|b| classify_body_side(&b.name))
        .collect();

    let mut own_canonical: Vec<Option<CanonicalBone>> = vec![None; n];
    let mut landmarks: HashMap<CanonicalBone, usize> = HashMap::new();
    let mut spine_bones: Vec<usize> = Vec::new();
    let mut overrides: HashMap<String, CanonicalBone> = HashMap::new();

    for (i, bone) in skel.bones.iter().enumerate() {
        let tokens = tokenize(&bone.name);
        let lower = bone.name.trim().to_ascii_lowercase();
        let raw_toks: Vec<&str> = lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|t| !t.is_empty())
            .collect();

        if is_helper_or_accessory(&lower, &tokens, &raw_toks) {
            continue;
        }
        match classify_primary_name(&tokens, &raw_toks, side[i]) {
            Some(PrimaryClass::Bone(c)) => {
                // Shallowest non-helper bone wins each canonical landmark.
                let replace = landmarks.get(&c).is_none_or(|&prev| depth[i] < depth[prev]);
                if replace {
                    landmarks.insert(c, i);
                }
            }
            Some(PrimaryClass::Spine) => spine_bones.push(i),
            None => {}
        }
    }

    // Resolve Spine and Chest identically to RigMap (shallowest spine -> Spine,
    // neck's spine parent or last spine -> Chest).
    spine_bones.sort_by_key(|&i| (depth[i], i));
    if let Some(&first) = spine_bones.first() {
        landmarks.insert(CanonicalBone::Spine, first);
    }
    let neck_parent = landmarks
        .get(&CanonicalBone::Neck)
        .and_then(|&neck| safe_parents[neck]);
    let chest = neck_parent
        .filter(|p| spine_bones.contains(p))
        .or_else(|| spine_bones.last().copied());
    if let Some(c_idx) = chest.filter(|&c| Some(&c) != landmarks.get(&CanonicalBone::Spine)) {
        landmarks.insert(CanonicalBone::Chest, c_idx);
    }

    for (&c, &idx) in &landmarks {
        own_canonical[idx] = Some(c);
        overrides.insert(skel.bones[idx].name.clone(), c);
    }

    // Build RigMap using overrides so helper bones (`ik_hand_l`, `corrective_*`) can
    // never hijack a primary landmark, and re-propagate safely if topology is non-standard.
    let mut rig = RigMap::build(skel, &overrides);
    rig.landmarks = landmarks.clone();
    if !is_standard_topo(skel) {
        let mut bl = vec![None; n];
        for &i in &order {
            bl[i] = own_canonical[i]
                .or_else(|| safe_parents[i].and_then(|p| bl[p]))
                .or_else(|| spine_bones.contains(&i).then_some(CanonicalBone::Spine));
        }
        rig.bone_landmark = bl;
    } else {
        let mut bl = vec![None; n];
        for i in 0..n {
            bl[i] = own_canonical[i]
                .or_else(|| {
                    let p = skel.bones[i].parent;
                    (p >= 0 && (p as usize) < i)
                        .then(|| bl[p as usize])
                        .flatten()
                })
                .or_else(|| spine_bones.contains(&i).then_some(CanonicalBone::Spine));
        }
        rig.bone_landmark = bl;
    }

    // Classify twist/roll bones (using parent canonical context when ambiguous, e.g. UT3 `b_LeftArmRoll`).
    let mut twist = vec![None; n];
    for (i, bone) in skel.bones.iter().enumerate() {
        let lower = bone.name.trim().to_ascii_lowercase();
        let tokens = tokenize(&bone.name);
        twist[i] = classify_twist_role(&lower, &tokens, i, skel, &own_canonical);
    }

    ClassifiedSkeleton {
        rig,
        own_canonical,
        side,
        twist,
        spine_bones,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrimaryClass {
    Spine,
    Bone(CanonicalBone),
}

fn is_helper_or_accessory(lower: &str, tokens: &[String], raw_toks: &[&str]) -> bool {
    if lower.contains("twist")
        || lower.contains("roll")
        || lower.contains("corrective")
        || lower.contains("metacarpal")
        || lower.contains("finger")
        || lower.contains("thumb")
        || lower.contains("pinky")
        || lower.contains("ponytail")
        || lower.contains("armbl")
        || lower.contains("armbr")
        || lower.contains("armb_")
        || lower.contains("_l_shoulder")
        || lower.contains("_r_shoulder")
        || lower.contains(" l shoulder")
        || lower.contains(" r shoulder")
    {
        return true;
    }

    const HELPER_TOKENS: &[&str] = &[
        "ik",
        "roll",
        "twist",
        "foretwist",
        "uptwist",
        "armtwist",
        "corrective",
        "correctiveroot",
        "metacarpal",
        "finger",
        "thumb",
        "index",
        "middle",
        "ring",
        "pinky",
        "nub",
        "end",
        "dummy",
        "weapon",
        "socket",
        "attach",
        "prop",
        "bicep",
        "deltoid",
        "pectoral",
        "pec",
        "cannon",
        "helper",
        "skirt",
        "cloth",
        "cape",
        "hair",
        "ponytail",
        "jaw",
        "eye",
        "brow",
        "lip",
        "ear",
        "tongue",
        "teeth",
        "chin",
        "cheek",
        "nose",
        "lid",
        "vb",
        "shinhelper",
        "inner",
        "outer",
        "bck",
        "fwd",
        "wing",
        "tail",
    ];

    tokens.iter().any(|t| HELPER_TOKENS.contains(&t.as_str()))
        || raw_toks.iter().any(|t| HELPER_TOKENS.contains(t))
}

fn classify_primary_name(
    tokens: &[String],
    raw_toks: &[&str],
    side: BodySide,
) -> Option<PrimaryClass> {
    use CanonicalBone::*;

    // UC2 Nali primary arms: `b_armAL_upper`, `b_armAL_lower`, `b_armAL_hand`.
    if raw_toks.contains(&"armal") || raw_toks.contains(&"armar") {
        let is_left = raw_toks.contains(&"armal");
        if raw_toks.contains(&"upper") {
            return Some(PrimaryClass::Bone(if is_left {
                LeftUpperArm
            } else {
                RightUpperArm
            }));
        }
        if raw_toks.contains(&"lower") {
            return Some(PrimaryClass::Bone(if is_left {
                LeftForearm
            } else {
                RightForearm
            }));
        }
        if raw_toks.contains(&"hand") {
            return Some(PrimaryClass::Bone(if is_left {
                LeftHand
            } else {
                RightHand
            }));
        }
    }

    // Strip pure side tokens and strip glued `[lr]` prefix in tokens like `lforearm`.
    let mut clean: Vec<String> = Vec::with_capacity(tokens.len());
    for t in tokens {
        match t.as_str() {
            "l" | "left" | "r" | "right" => {}
            _ => {
                if let Some(rest) = t.strip_prefix('l').or_else(|| t.strip_prefix('r')) {
                    if is_glued_side_stem(rest) {
                        clean.push(rest.to_string());
                        continue;
                    }
                }
                clean.push(t.clone());
            }
        }
    }

    let sided = |l: CanonicalBone, r: CanonicalBone| match side {
        BodySide::Left => Some(PrimaryClass::Bone(l)),
        BodySide::Right => Some(PrimaryClass::Bone(r)),
        BodySide::Center => None,
    };

    for start in 0..clean.len() {
        let core: String = clean[start..].concat();
        if core.starts_with("spine") && core[5..].chars().all(|c| c.is_ascii_digit()) {
            return Some(PrimaryClass::Spine);
        }
        let stem = core.trim_end_matches(|c: char| c.is_ascii_digit());
        let hit = match stem {
            "pelvis" | "hips" | "hip" => Some(PrimaryClass::Bone(Pelvis)),
            "neck" => Some(PrimaryClass::Bone(Neck)),
            "head" => Some(PrimaryClass::Bone(Head)),
            "clavicle" | "clav" | "shoulder" | "collar" => sided(LeftClavicle, RightClavicle),
            "upperarm" | "armupper" | "uparm" | "uarm" | "arm" => {
                sided(LeftUpperArm, RightUpperArm)
            }
            "forearm" | "lowerarm" | "armlower" | "farm" => sided(LeftForearm, RightForearm),
            "hand" | "wrist" => sided(LeftHand, RightHand),
            "thigh" | "upperleg" | "legupper" | "upleg" => sided(LeftThigh, RightThigh),
            "calf" | "lowerleg" | "leglower" | "shin" | "leg" => sided(LeftCalf, RightCalf),
            "foot" | "ankle" => sided(LeftFoot, RightFoot),
            "toe" | "toebase" | "ball" | "toes" => sided(LeftToe, RightToe),
            _ => None,
        };
        if hit.is_some() {
            return hit;
        }
    }
    None
}

fn classify_twist_role(
    lower: &str,
    tokens: &[String],
    idx: usize,
    skel: &IrSkeleton,
    own_canonical: &[Option<CanonicalBone>],
) -> Option<TwistRole> {
    let has_roll_kw = lower.contains("roll")
        || lower.contains("twist")
        || tokens.iter().any(|t| {
            matches!(
                t.as_str(),
                "roll" | "twist" | "foretwist" | "uptwist" | "armtwist"
            )
        });
    if !has_roll_kw {
        return None;
    }

    if lower.contains("forearm")
        || lower.contains("lowerarm")
        || lower.contains("armlower")
        || lower.contains("foretwist")
        || lower.contains("wrist")
    {
        return Some(TwistRole::ForearmRoll);
    }
    if lower.contains("upperarm")
        || lower.contains("uparm")
        || lower.contains("armupper")
        || lower.contains("uptwist")
    {
        return Some(TwistRole::UpperArmRoll);
    }
    if lower.contains("thigh") || lower.contains("upperleg") || lower.contains("legupper") {
        return Some(TwistRole::ThighRoll);
    }
    if lower.contains("calf")
        || lower.contains("lowerleg")
        || lower.contains("leglower")
        || lower.contains("shin")
    {
        return Some(TwistRole::CalfRoll);
    }

    // Disambiguate generic names like UT3 `b_LeftArmRoll` via parent canonical bone.
    for anc in safe_ancestors(skel, idx) {
        if let Some(c) = own_canonical[anc] {
            return match c {
                CanonicalBone::LeftForearm | CanonicalBone::RightForearm => {
                    Some(TwistRole::ForearmRoll)
                }
                CanonicalBone::LeftUpperArm | CanonicalBone::RightUpperArm => {
                    Some(TwistRole::UpperArmRoll)
                }
                CanonicalBone::LeftCalf | CanonicalBone::RightCalf => Some(TwistRole::CalfRoll),
                CanonicalBone::LeftThigh | CanonicalBone::RightThigh => Some(TwistRole::ThighRoll),
                _ => None,
            };
        }
    }

    if lower.contains("arm") {
        Some(TwistRole::UpperArmRoll)
    } else if lower.contains("leg") {
        Some(TwistRole::ThighRoll)
    } else {
        None
    }
}

/// Infer a target [`CanonicalBone`] from an unmapped helper bone's name (such as
/// `ik_hand_l`, `ik_foot_r`, `index_metacarpal_l`, `b_LeftLegCannon`, or
/// `thigh_correctiveRoot_l`).
fn infer_helper_landmark(name: &str, side: BodySide) -> Option<CanonicalBone> {
    use CanonicalBone::*;
    let lower = name.trim().to_ascii_lowercase();
    let sided = |l: CanonicalBone, r: CanonicalBone| match side {
        BodySide::Left => Some(l),
        BodySide::Right => Some(r),
        BodySide::Center => None,
    };

    if lower.contains("finger")
        || lower.contains("thumb")
        || lower.contains("index")
        || lower.contains("middle")
        || lower.contains("ring")
        || lower.contains("pinky")
        || lower.contains("metacarpal")
        || lower.contains("hand")
        || lower.contains("wrist")
        || lower.contains("weapon")
    {
        return sided(LeftHand, RightHand);
    }
    if lower.contains("forearm") || lower.contains("lowerarm") || lower.contains("armlower") {
        return sided(LeftForearm, RightForearm);
    }
    if lower.contains("upperarm")
        || lower.contains("uparm")
        || lower.contains("armupper")
        || lower.contains("bicep")
        || lower.contains("deltoid")
    {
        return sided(LeftUpperArm, RightUpperArm);
    }
    if lower.contains("clavicle") || lower.contains("pec") || lower.contains("shoulder") {
        return sided(LeftClavicle, RightClavicle);
    }
    if lower.contains("toe") || lower.contains("ball") {
        return sided(LeftToe, RightToe);
    }
    if lower.contains("foot") || lower.contains("ankle") {
        return sided(LeftFoot, RightFoot);
    }
    if lower.contains("calf")
        || lower.contains("lowerleg")
        || lower.contains("leglower")
        || lower.contains("shin")
        || lower.contains("cannon")
    {
        return sided(LeftCalf, RightCalf);
    }
    if lower.contains("thigh") || lower.contains("upperleg") || lower.contains("legupper") {
        return sided(LeftThigh, RightThigh);
    }
    if lower.contains("head") || lower.contains("jaw") || lower.contains("eye") {
        return Some(Head);
    }
    if lower.contains("neck") {
        return Some(Neck);
    }
    if lower.contains("pelvis") || lower.contains("hip") {
        return Some(Pelvis);
    }
    None
}
