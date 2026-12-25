// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Weapon part mixer: build a weapon from parts (barrel, stock, scope, grip,
//! magazine, body) of weapons from any supported Unreal game, and pair each
//! fire mode with any projectile.
//!
//! The flow a CLI or viewer drives:
//!
//! 1. Load each weapon with [`load_weapon`] (mesh by name, or through its
//!    script class) and each projectile with [`load_projectile`].
//! 2. [`analyze`] a weapon to show its parts, frame and muzzle.
//! 3. Describe the build as a [`WeaponRecipe`] (serde JSON) and call
//!    [`mix_weapon`].
//! 4. [`write_weapon_folder`] writes the glTF, each projectile's glTF and a
//!    `weapon.json` with sockets and fire modes.
//!
//! The **base** weapon supplies the skeleton, the animations and every part
//! no pick claims. A picked part is moved so its attachment point (rear of a
//! barrel, front of a stock, bottom of a scope, top of a grip) lands on the
//! base's, turned into the base's frame and scaled by the ratio of the two
//! weapons' lengths. It is then carried by the base: rigidly bound to the
//! bone that moved the part it replaces (skeletal weapons), or following
//! that part's vertices frame by frame (UE1 vertex-animated weapons).

pub mod classdefs;
pub mod load;
pub mod math;
pub mod parts;
pub mod projectile;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use self::math::{basis_change, cross, mul, quat_from_m3, rigid_fit, scale, sub, transpose, V3};
use crate::error::{ParseError, Result};
use crate::ir::closure::{CharacterClosure, CharacterSource};
use crate::ir::fidelity::FidelitySeverity;
use crate::ir::{IrCharacter, IrInfluence, IrMeshSection, IrMorphTarget, IrSocket, IrVertex};

pub use self::load::{
    load_mesh, load_weapon, FireModeInfo, LoadedWeapon, WeaponClassInfo, WeaponSourceRef,
    WeaponView,
};
pub use self::parts::{Axis, FrameBox, SplitRule, WeaponFrame, WeaponPart};
pub use self::projectile::{
    load_projectile, LoadedProjectile, ProjectileProfile, ProjectileRef, PROJECTILE_PROPERTIES,
};

fn one() -> f32 {
    1.0
}

fn is_one(v: &f32) -> bool {
    *v == 1.0
}

fn is_zero_v3(v: &[f32; 3]) -> bool {
    *v == [0.0; 3]
}

/// These parts come from this source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeaponPartPick {
    pub source: String,
    pub parts: Vec<WeaponPart>,
    /// Extra size factor on top of the automatic length match.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub scale: f32,
    /// Translation nudge `[x, y, z]` in the base weapon's Unreal units.
    #[serde(default, skip_serializing_if = "is_zero_v3")]
    pub offset: [f32; 3],
    /// Rotation nudge `[rx, ry, rz]` in degrees around the part's mount anchor.
    #[serde(default, skip_serializing_if = "is_zero_v3")]
    pub rotation: [f32; 3],
}

impl Default for WeaponPartPick {
    fn default() -> Self {
        Self {
            source: String::new(),
            parts: Vec::new(),
            scale: 1.0,
            offset: [0.0; 3],
            rotation: [0.0; 3],
        }
    }
}

impl WeaponPartPick {
    pub fn new(source: impl Into<String>, parts: Vec<WeaponPart>) -> Self {
        Self {
            source: source.into(),
            parts,
            ..Default::default()
        }
    }

    pub fn nudge(&self) -> crate::mixer::PartNudge {
        crate::mixer::PartNudge {
            offset: self.offset,
            rotation: self.rotation,
            scale: self.scale,
        }
    }
}

/// One fire mode of the new weapon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FireModePick {
    /// `primary`, `alt`, or any label.
    pub mode: String,
    /// Projectile id (a key of [`WeaponRecipe::projectiles`]); none = keep
    /// the base weapon's (instant hit or its own projectile).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projectile: Option<String>,
    /// Canonical key -> value, applied last (`speed`, `damage`,
    /// `damage_radius`, `momentum`, `lifespan`, `fire_rate`, ...).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub overrides: BTreeMap<String, f32>,
}

/// A saved weapon build.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeaponRecipe {
    pub name: String,
    /// Source whose skeleton, animations and unpicked parts the weapon uses.
    pub base: String,
    /// Part picks, applied in order (a later pick of the same part wins).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<WeaponPartPick>,
    /// Parts to leave off entirely (e.g. `hands` for a world model).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<WeaponPart>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fire_modes: Vec<FireModePick>,
    #[serde(default)]
    pub sources: BTreeMap<String, WeaponSourceRef>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub projectiles: BTreeMap<String, ProjectileRef>,
}

impl WeaponRecipe {
    /// Keep relative packages and skins pointing at the same files after export.
    fn for_export(&self, input: &Path, dir: &Path) -> Result<Self> {
        let from = std::path::absolute(input)?
            .parent()
            .unwrap_or(Path::new("."))
            .canonicalize()?;
        let to = std::path::absolute(dir)?;
        // The output may be new, or nested below a symlink.
        let mut up = PathBuf::new();
        let mut prefix = from.clone(); // Different drives need an absolute path.
        for ancestor in to.ancestors() {
            let Ok(existing) = ancestor.canonicalize() else {
                up.push("..");
                continue;
            };
            for parent in existing.ancestors() {
                if let Ok(rest) = from.strip_prefix(parent) {
                    prefix = up.join(rest);
                    break;
                }
                up.push("..");
            }
            break;
        }
        let mut recipe = self.clone();
        let rebase = |path: &mut PathBuf| {
            if !path.has_root() && crate::recipe_file::split_game_path(path).is_none() {
                *path = prefix.join(&*path);
            }
        };
        for src in recipe.sources.values_mut() {
            rebase(&mut src.package);
            src.skins.iter_mut().for_each(rebase);
        }
        for src in recipe.projectiles.values_mut() {
            rebase(&mut src.package);
            src.skins.iter_mut().for_each(rebase);
        }
        Ok(recipe)
    }

    /// Part -> source id (absent = removed).
    pub fn assignment(&self) -> BTreeMap<WeaponPart, String> {
        let mut out: BTreeMap<WeaponPart, String> = WeaponPart::ALL
            .into_iter()
            .map(|p| (p, self.base.clone()))
            .collect();
        for pick in &self.parts {
            for &p in &pick.parts {
                out.insert(p, pick.source.clone());
            }
        }
        for p in &self.remove {
            out.remove(p);
        }
        out
    }
}

/// A weapon split into parts, with its frame and muzzle.
#[derive(Debug, Clone, Serialize)]
pub struct WeaponAnalysis {
    pub name: String,
    pub frame: WeaponFrame,
    /// Part of every triangle.
    #[serde(skip)]
    pub triangle_parts: Vec<WeaponPart>,
    /// Per-triangle bone-name override (`None` = geometric split).
    #[serde(skip)]
    pub bone_hint: Vec<Option<WeaponPart>>,
    /// Geometric cut thresholds used for this weapon.
    #[serde(skip)]
    pub split: parts::SplitRule,
    /// Triangles per part present.
    pub part_triangles: BTreeMap<WeaponPart, usize>,
    pub boxes: BTreeMap<WeaponPart, FrameBox>,
    /// Cut-face anchors in frame space (`Barrel`/`Stock` centered on joint slice).
    #[serde(skip)]
    pub joint_anchors: BTreeMap<WeaponPart, V3>,
    /// Cross-section diameters at each part's joint face.
    #[serde(skip)]
    pub joint_diams: BTreeMap<WeaponPart, f32>,
    /// Muzzle in mesh space.
    pub muzzle: V3,
    /// Where the muzzle came from (`socket X`, `bone X`, `barrel tip`).
    pub muzzle_from: String,
    /// Vertex-animated (UE1) rather than skinned.
    pub vertex_animated: bool,
}

impl WeaponAnalysis {
    fn has_bone_part(&self, part: WeaponPart) -> bool {
        self.bone_hint.contains(&Some(part))
    }

    fn stock_cut_t(&self) -> f32 {
        let min = self.frame.extent.min[0];
        let max = self.frame.extent.max[0];
        min + self.split.stock_end * (max - min)
    }

    fn barrel_cut_t(&self) -> f32 {
        let min = self.frame.extent.min[0];
        let max = self.frame.extent.max[0];
        min + self.split.barrel_start * (max - min)
    }
}

/// Split `closure`'s mesh into parts using `r`'s overrides.
pub fn analyze(closure: &CharacterClosure, r: &WeaponSourceRef) -> WeaponAnalysis {
    let ch = &closure.character;
    let mesh = &ch.mesh;
    let overrides: HashMap<String, WeaponPart> =
        r.bone_parts.iter().map(|(k, v)| (k.clone(), *v)).collect();
    let bones = parts::bone_parts(&ch.skeleton, &overrides);
    // A single-bone mesh (UE1 vertex mesh, static mesh) has no part bones.
    let hint = if ch.skeleton.bone_count() > 1 {
        parts::triangle_bone_parts(mesh, &bones)
    } else {
        vec![None; mesh.indices.len() / 3]
    };
    let globals = bone_globals(ch);
    let muzzle_hint = mesh
        .sockets
        .iter()
        .find(|s| parts::is_muzzle_name(&s.name))
        .and_then(|s| {
            let (rot, pos) = globals.get(s.bone as usize)?;
            Some((
                math::add(mul(rot, s.translation), *pos),
                format!("socket {}", s.name),
            ))
        })
        .or_else(|| {
            ch.skeleton
                .bones
                .iter()
                .enumerate()
                .find(|(_, b)| parts::is_muzzle_name(&b.name))
                .and_then(|(i, b)| Some((globals.get(i)?.1, format!("bone {}", b.name))))
        });
    let rear_hint = {
        let mut sum = [0.0f32; 3];
        let mut n = 0usize;
        for (t, tri) in mesh.indices.as_chunks::<3>().0.iter().enumerate() {
            if hint.get(t).copied().flatten() == Some(WeaponPart::Hands) {
                for &vi in tri {
                    if let Some(v) = mesh.vertices.get(vi as usize) {
                        sum = math::add(sum, v.position);
                        n += 1;
                    }
                }
            }
        }
        if n > 0 {
            Some(scale(sum, 1.0 / n as f32))
        } else {
            let mut rsum = [0.0f32; 3];
            let mut rn = 0usize;
            for (i, b) in ch.skeleton.bones.iter().enumerate() {
                if !parts::is_muzzle_name(&b.name) && parts::is_rear_name(&b.name) {
                    if let Some(&(_, pos)) = globals.get(i) {
                        rsum = math::add(rsum, pos);
                        rn += 1;
                    }
                }
            }
            (rn > 0).then(|| scale(rsum, 1.0 / rn as f32))
        }
    };
    let frame = parts::detect_frame_with_rear(
        mesh,
        &hint,
        r.forward,
        r.up,
        muzzle_hint.as_ref().map(|m| m.0),
        rear_hint,
    );
    let triangle_parts = parts::triangle_parts(mesh, &frame, &hint, &r.split);
    let boxes = parts::part_boxes(mesh, &frame, &triangle_parts);
    let has_bone = |target: WeaponPart| hint.contains(&Some(target));
    let span_t = frame.extent.max[0] - frame.extent.min[0];
    let stock_cut_t = frame.extent.min[0] + r.split.stock_end * span_t;
    let barrel_cut_t = frame.extent.min[0] + r.split.barrel_start * span_t;
    let mut joint_anchors = BTreeMap::new();
    let mut joint_diams = BTreeMap::new();
    for p in WeaponPart::ALL {
        if p == WeaponPart::Hands {
            continue;
        }
        let (mut a, mut d) =
            parts::joint_anchor_and_diameter(p, mesh, &frame, &triangle_parts, &boxes);
        let plane_t = match p {
            WeaponPart::Barrel
                if !has_bone(WeaponPart::Barrel) && boxes.contains_key(&WeaponPart::Barrel) =>
            {
                Some(barrel_cut_t)
            }
            WeaponPart::Stock
                if !has_bone(WeaponPart::Stock) && boxes.contains_key(&WeaponPart::Stock) =>
            {
                Some(stock_cut_t)
            }
            _ => None,
        };
        if let Some(cut_t) = plane_t {
            if let Some((pa, pd)) =
                parts::cut_plane_section(mesh, &frame, &hint, &triangle_parts, cut_t)
            {
                a = pa;
                if pd.is_some() {
                    d = pd;
                }
            }
        }
        joint_anchors.insert(p, a);
        if let Some(d) = d {
            joint_diams.insert(p, d);
        }
    }
    let mut part_triangles = BTreeMap::new();
    for p in &triangle_parts {
        *part_triangles.entry(*p).or_insert(0) += 1;
    }
    let (muzzle, muzzle_from) = match muzzle_hint {
        Some((p, from)) => (p, from),
        None => (
            frame.to_mesh(parts::muzzle(&boxes, &frame, None)),
            if boxes.contains_key(&WeaponPart::Barrel) {
                "barrel tip".into()
            } else {
                "front of the weapon".into()
            },
        ),
    };
    WeaponAnalysis {
        name: ch.name.clone(),
        frame,
        triangle_parts,
        bone_hint: hint,
        split: r.split,
        part_triangles,
        boxes,
        joint_anchors,
        joint_diams,
        muzzle,
        muzzle_from,
        vertex_animated: !mesh.morph_targets.is_empty(),
    }
}

/// Bind-pose rotation and position of every bone in mesh space (Standard IR).
fn bone_globals(ch: &IrCharacter) -> Vec<(math::M3, V3)> {
    ch.skeleton
        .global_bind_matrices()
        .iter()
        .map(|m| {
            // Column-major 4x4 -> row-major 3x3 + translation.
            let rot = [[m[0], m[4], m[8]], [m[1], m[5], m[9]], [m[2], m[6], m[10]]];
            (rot, [m[12], m[13], m[14]])
        })
        .collect()
}

/// A named point on the mixed weapon.
#[derive(Debug, Clone, Serialize)]
pub struct WeaponSocket {
    pub name: String,
    pub part: WeaponPart,
    pub bone: String,
    /// Mesh space (Unreal units, the base weapon's axes).
    pub position: V3,
    pub forward: V3,
    pub up: V3,
}

/// One fire mode of the mixed weapon, with its merged numbers.
#[derive(Debug, Clone, Serialize)]
pub struct MixedFireMode {
    pub mode: String,
    pub projectile: Option<String>,
    pub projectile_class: Option<String>,
    pub instant_hit: bool,
    /// Weapon class numbers, then projectile class numbers, then overrides.
    pub properties: BTreeMap<String, f32>,
    /// Effect objects of the projectile (not converted).
    pub effects: BTreeMap<String, String>,
}

/// The result of [`mix_weapon`].
#[derive(Debug, Clone)]
pub struct MixedWeapon {
    pub name: String,
    pub closure: CharacterClosure,
    /// Part -> source id, for the parts the weapon has.
    pub parts: BTreeMap<WeaponPart, String>,
    pub sockets: Vec<WeaponSocket>,
    pub fire_modes: Vec<MixedFireMode>,
}

/// `x -> to + size * rot * (x - from)`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Placement {
    rot: math::M3,
    size: f32,
    from: V3,
    to: V3,
}

impl Placement {
    const IDENTITY: Placement = Placement {
        rot: math::M3_IDENTITY,
        size: 1.0,
        from: [0.0; 3],
        to: [0.0; 3],
    };

    fn translate(from: V3, to: V3) -> Placement {
        Placement {
            from,
            to,
            ..Placement::IDENTITY
        }
    }

    fn apply(&self, p: V3) -> V3 {
        math::add(scale(mul(&self.rot, sub(p, self.from)), self.size), self.to)
    }
}

/// Rigid carrier of a moved part in the base.
enum Carrier {
    /// Skinned base: bind to this bone.
    Bone(u32),
    /// Vertex-animated base: follow these base vertices.
    Vertices(Vec<usize>),
}

/// Build the mixed weapon. `sources` maps every weapon id the recipe uses to
/// its loaded weapon, `projectiles` every projectile id.
pub fn mix_weapon(
    recipe: &WeaponRecipe,
    sources: &HashMap<String, LoadedWeapon>,
    projectiles: &HashMap<String, LoadedProjectile>,
) -> Result<MixedWeapon> {
    let get = |id: &str| {
        sources.get(id).ok_or_else(|| {
            ParseError::Unsupported(format!("weapon recipe references unknown source `{id}`"))
        })
    };
    let source_ref = |id: &str| recipe.sources.get(id).cloned().unwrap_or_default();
    let base = get(&recipe.base)?;
    let base_ch = &base.closure.character;
    let base_mesh = &base_ch.mesh;
    let assignment = recipe.assignment();

    let mut character = IrCharacter::new(recipe.name.clone());
    character.skeleton = base_ch.skeleton.clone();
    character.animations = base_ch.animations.clone();
    character.mesh.name = recipe.name.clone();
    character.mesh.meters_per_uu = base_mesh.meters_per_uu;
    character.mesh.legacy_placement = base_mesh.legacy_placement;
    character.mesh.morph_sequences = base_mesh.morph_sequences.clone();
    character.mesh.morph_targets = base_mesh
        .morph_targets
        .iter()
        .map(|m| IrMorphTarget::new(m.name.clone()))
        .collect();

    let mut order = vec![recipe.base.clone()];
    for pick in &recipe.parts {
        if !order.contains(&pick.source) {
            order.push(pick.source.clone());
        }
    }
    let mut out = CharacterClosure::new(
        CharacterSource::Mixed {
            name: recipe.name.clone(),
            sources: order.clone(),
        },
        character,
    );
    let mut by_slot: BTreeMap<usize, Vec<u32>> = BTreeMap::new();

    // Analyses of every source used.
    let mut ans: HashMap<String, WeaponAnalysis> = HashMap::new();
    for id in &order {
        let src = get(id)?;
        ans.insert(id.clone(), analyze(&src.closure, &source_ref(id)));
    }
    let base_an = &ans[&recipe.base];
    let base_axes = base_an.frame.axes();
    let mut pick_nudge: BTreeMap<WeaponPart, crate::mixer::PartNudge> = BTreeMap::new();
    for pick in &recipe.parts {
        let n = pick.nudge().sanitized();
        for &p in &pick.parts {
            pick_nudge.insert(p, n);
        }
    }
    let anchor_of = |an: &WeaponAnalysis, p: WeaponPart| {
        let local = an
            .joint_anchors
            .get(&p)
            .copied()
            .unwrap_or_else(|| parts::anchor(p, &an.boxes, &an.frame));
        an.frame.to_mesh(local)
    };
    let body_src = assignment
        .get(&WeaponPart::Body)
        .filter(|s| **s != recipe.base)
        .cloned();
    let body_nudge = pick_nudge
        .get(&WeaponPart::Body)
        .copied()
        .unwrap_or_default();
    let body_scale_on_base = match &body_src {
        Some(b) => (base_an.frame.length() / ans[b].frame.length()) * body_nudge.scale,
        None => body_nudge.scale,
    };
    let target_body_an = body_src.as_deref().map_or(base_an, |b| &ans[b]);
    // A donor's part, turned into the base's frame and sized by blending
    // weapon length with receiver-joint cross-section fit (nudge applied separately).
    let donor = |id: &str, p: WeaponPart, to: V3| {
        let an = &ans[id];
        let len_scale = base_an.frame.length() / an.frame.length();
        let size = if p == WeaponPart::Body || p == WeaponPart::Hands {
            len_scale
        } else {
            let target_diam = match p {
                WeaponPart::Barrel | WeaponPart::Stock => target_body_an
                    .joint_diams
                    .get(&p)
                    .or_else(|| target_body_an.joint_diams.get(&WeaponPart::Body)),
                _ => target_body_an.joint_diams.get(&WeaponPart::Body),
            };
            match (target_diam, an.joint_diams.get(&p)) {
                (Some(&td), Some(&sd)) if td > 1e-5 && sd > 1e-5 => {
                    let seam_scale = (td * body_scale_on_base) / sd;
                    let (w_len, lo_f, hi_f) = match p {
                        WeaponPart::Barrel | WeaponPart::Stock => (0.45f32, 0.50f32, 1.55f32),
                        _ => (0.55f32, 0.60f32, 1.45f32),
                    };
                    let blended = len_scale.powf(w_len) * seam_scale.powf(1.0 - w_len);
                    blended.clamp(len_scale * lo_f, len_scale * hi_f)
                }
                _ => len_scale,
            }
        };
        Placement {
            rot: basis_change(&an.frame.axes(), &base_axes),
            size,
            from: anchor_of(an, p),
            to,
        }
    };
    // Where part `p` attaches: on the base's body, or on a swapped-in body
    // where that body's own weapon had it (following any Body nudge).
    let body_anchor = anchor_of(base_an, WeaponPart::Body);
    let mount = |p: WeaponPart| {
        let raw = match &body_src {
            Some(b) => donor(b, WeaponPart::Body, body_anchor).apply(anchor_of(&ans[b], p)),
            None => anchor_of(base_an, p),
        };
        if p == WeaponPart::Body || p == WeaponPart::Hands {
            raw
        } else {
            body_nudge.apply_point(raw, body_anchor)
        }
    };
    let pivot = |p: WeaponPart| {
        if p == WeaponPart::Body {
            body_anchor
        } else {
            mount(p)
        }
    };
    let placement = |id: &str, p: WeaponPart| {
        if id != recipe.base {
            donor(id, p, pivot(p))
        } else if (body_src.is_some() || !body_nudge.is_identity())
            && p != WeaponPart::Body
            && p != WeaponPart::Hands
        {
            // A kept base part follows the new or nudged body.
            Placement::translate(anchor_of(base_an, p), mount(p))
        } else {
            Placement::IDENTITY
        }
    };

    // Base geometry of the parts it keeps, one group per (placement, non-identity nudge).
    let keep: BTreeSet<WeaponPart> = assignment
        .iter()
        .filter(|(_, s)| **s == recipe.base)
        .map(|(&p, _)| p)
        .collect();
    let mut groups: Vec<(Placement, Option<WeaponPart>, Vec<WeaponPart>)> = Vec::new();
    for &p in &keep {
        let place = placement(&recipe.base, p);
        let nudged_part = pick_nudge.get(&p).filter(|n| !n.is_identity()).map(|_| p);
        match groups
            .iter_mut()
            .find(|(g, np, _)| *g == place && *np == nudged_part)
        {
            Some((_, _, parts)) => parts.push(p),
            None => groups.push((place, nudged_part, vec![p])),
        }
    }
    let mut slot_maps: HashMap<String, HashMap<usize, usize>> = HashMap::new();
    for (place, nudged_part, group) in &groups {
        let nudge = nudged_part
            .and_then(|p| pick_nudge.get(&p).copied())
            .unwrap_or_default();
        let nudged_pivot = nudged_part.map(pivot).unwrap_or([0.0; 3]);
        let base_slots = slot_maps.entry(recipe.base.clone()).or_default();
        let mut emit_base = |parts_slice: &[WeaponPart],
                             exclude: &[WeaponPart],
                             clip_min: Option<f32>,
                             clip_max: Option<f32>| {
            let emitted = append_clipped_triangles(
                &mut out,
                &base.closure,
                base_an,
                parts_slice,
                exclude,
                clip_min,
                clip_max,
                base_slots,
                &mut by_slot,
                |v| IrVertex {
                    position: nudge.apply_point(place.apply(v.position), nudged_pivot),
                    normal: nudge.apply_normal(mul(&place.rot, v.normal)),
                    ..v.clone()
                },
            );
            for (k, target) in base_mesh.morph_targets.iter().enumerate() {
                let deltas = &mut out.character.mesh.morph_targets[k].position_deltas;
                deltas.resize(out.character.mesh.vertices.len(), [0.0; 3]);
                for &(dst, src_vi, w) in &emitted {
                    let mut d = [0.0f32; 3];
                    for j in 0..3 {
                        if w[j] > 0.0 {
                            if let Some(&delta) = target.position_deltas.get(src_vi[j]) {
                                d = math::add(d, scale(delta, w[j]));
                            }
                        }
                    }
                    let placed_d = scale(mul(&place.rot, d), place.size);
                    let transformed = if nudge.is_identity() {
                        placed_d
                    } else {
                        scale(mul(&nudge.rotation_matrix(), placed_d), nudge.scale)
                    };
                    deltas[dst] = transformed;
                }
            }
        };
        if group.contains(&WeaponPart::Body) {
            let cmin = (!group.contains(&WeaponPart::Stock)
                && !base_an.has_bone_part(WeaponPart::Stock))
            .then(|| base_an.stock_cut_t());
            let cmax = (!group.contains(&WeaponPart::Barrel)
                && !base_an.has_bone_part(WeaponPart::Barrel))
            .then(|| base_an.barrel_cut_t());
            let excl: Vec<WeaponPart> = [WeaponPart::Scope, WeaponPart::Grip, WeaponPart::Magazine]
                .into_iter()
                .filter(|p| !group.contains(p))
                .collect();
            emit_base(group, &excl, cmin, cmax);
        } else {
            for &p in group {
                let (cmin, cmax, excl): (Option<f32>, Option<f32>, Vec<WeaponPart>) = match p {
                    WeaponPart::Barrel if !base_an.has_bone_part(WeaponPart::Barrel) => (
                        Some(base_an.barrel_cut_t()),
                        None,
                        vec![
                            WeaponPart::Stock,
                            WeaponPart::Scope,
                            WeaponPart::Grip,
                            WeaponPart::Magazine,
                        ],
                    ),
                    WeaponPart::Stock if !base_an.has_bone_part(WeaponPart::Stock) => (
                        None,
                        Some(base_an.stock_cut_t()),
                        vec![
                            WeaponPart::Barrel,
                            WeaponPart::Scope,
                            WeaponPart::Grip,
                            WeaponPart::Magazine,
                        ],
                    ),
                    _ => (None, None, Vec::new()),
                };
                emit_base(&[p], &excl, cmin, cmax);
            }
        }
    }
    let mut present: BTreeSet<WeaponPart> = keep
        .iter()
        .copied()
        .filter(|p| base_an.part_triangles.contains_key(p))
        .collect();
    out.report.preserve(format!(
        "{} from base {} ({})",
        list(&present),
        recipe.base,
        base_ch.name
    ));

    // Moved parts.
    let barrel_nudge = pick_nudge
        .get(&WeaponPart::Barrel)
        .copied()
        .unwrap_or_default();
    let barrel_pivot = pivot(WeaponPart::Barrel);
    let mut muzzle = barrel_nudge.apply_point(
        match assignment.get(&WeaponPart::Barrel) {
            Some(id) => placement(id, WeaponPart::Barrel).apply(ans[id].muzzle),
            None => mount(WeaponPart::Barrel),
        },
        barrel_pivot,
    );
    // The assignment and nudge tables already hold the last pick for each part.
    let mut emitted_parts = BTreeSet::new();
    for pick in &recipe.parts {
        if pick.source == recipe.base {
            continue;
        }
        let src = get(&pick.source)?;
        let an = &ans[&pick.source];
        let rot = basis_change(&an.frame.axes(), &base_axes);
        let src_slots = slot_maps.entry(pick.source.clone()).or_default();
        for &part in &pick.parts {
            if assignment.get(&part) != Some(&pick.source) || !emitted_parts.insert(part) {
                continue;
            }
            if an.part_triangles.get(&part).copied().unwrap_or(0) == 0 {
                out.report.note(
                    FidelitySeverity::Warning,
                    "mesh",
                    format!("{} ({}) has no {}", pick.source, an.name, part.label()),
                );
                if part == WeaponPart::Barrel {
                    muzzle = barrel_nudge.apply_point(mount(WeaponPart::Barrel), barrel_pivot);
                }
                continue;
            }
            let (clip_min_t, clip_max_t, excl): (Option<f32>, Option<f32>, Vec<WeaponPart>) =
                match part {
                    WeaponPart::Barrel if !an.has_bone_part(WeaponPart::Barrel) => (
                        Some(an.barrel_cut_t()),
                        None,
                        vec![
                            WeaponPart::Stock,
                            WeaponPart::Scope,
                            WeaponPart::Grip,
                            WeaponPart::Magazine,
                        ],
                    ),
                    WeaponPart::Stock if !an.has_bone_part(WeaponPart::Stock) => (
                        None,
                        Some(an.stock_cut_t()),
                        vec![
                            WeaponPart::Barrel,
                            WeaponPart::Scope,
                            WeaponPart::Grip,
                            WeaponPart::Magazine,
                        ],
                    ),
                    WeaponPart::Body => {
                        let cmin = (!an.has_bone_part(WeaponPart::Stock)).then(|| an.stock_cut_t());
                        let cmax =
                            (!an.has_bone_part(WeaponPart::Barrel)).then(|| an.barrel_cut_t());
                        let excl = vec![WeaponPart::Scope, WeaponPart::Grip, WeaponPart::Magazine];
                        (cmin, cmax, excl)
                    }
                    _ => (None, None, Vec::new()),
                };
            present.insert(part);
            let place = placement(&pick.source, part);
            let nudge = pick_nudge.get(&part).copied().unwrap_or_default();
            let part_pivot = pivot(part);
            let carrier = carrier(base_ch, base_an, part);
            let bone = match &carrier {
                Carrier::Bone(b) => *b,
                Carrier::Vertices(_) => 0,
            };
            let first_new = out.character.mesh.vertices.len();
            append_clipped_triangles(
                &mut out,
                &src.closure,
                an,
                &[part],
                &excl,
                clip_min_t,
                clip_max_t,
                src_slots,
                &mut by_slot,
                |v| IrVertex {
                    position: nudge.apply_point(place.apply(v.position), part_pivot),
                    normal: nudge.apply_normal(mul(&rot, v.normal)),
                    uv: v.uv,
                    influences: vec![IrInfluence { bone, weight: 1.0 }],
                },
            );
            follow_carrier(&mut out, base_mesh, &carrier, first_new);
            if !src.closure.character.mesh.morph_targets.is_empty()
                || !src.closure.character.animations.is_empty()
            {
                out.report.loss(
                    FidelitySeverity::Lossy,
                    "animation",
                    format!(
                        "{} from {}: its own animation is dropped; it moves with the base",
                        part.label(),
                        pick.source
                    ),
                );
            }
            out.report.note(
                FidelitySeverity::Info,
                "mesh",
                format!(
                    "{} from {} ({}), scaled x{:.3}",
                    part.label(),
                    pick.source,
                    an.name,
                    place.size * nudge.scale
                ),
            );
        }
    }
    for p in &recipe.remove {
        out.report.note(
            FidelitySeverity::Info,
            "mesh",
            format!("{} removed", p.label()),
        );
    }

    for (slot, indices) in by_slot {
        let mesh = &mut out.character.mesh;
        mesh.sections.push(IrMeshSection {
            material_index: slot as i32,
            first_index: mesh.indices.len() as u32,
            index_count: indices.len() as u32,
        });
        mesh.indices.extend(indices);
    }

    // Sockets: the base's, minus its muzzle when the barrel changed, plus a
    // muzzle and a mount per part.
    let barrel_moved = assignment.get(&WeaponPart::Barrel) != Some(&recipe.base)
        || !barrel_nudge.is_identity()
        || muzzle != base_an.muzzle;
    out.character.mesh.sockets = base_mesh
        .sockets
        .iter()
        .filter(|s| !(barrel_moved && parts::is_muzzle_name(&s.name)))
        .cloned()
        .collect();
    let mut sockets = vec![(
        "Muzzle".to_string(),
        WeaponPart::Barrel,
        muzzle,
        carrier(base_ch, base_an, WeaponPart::Barrel),
    )];
    for &part in assignment.keys() {
        if part == WeaponPart::Hands {
            continue;
        }
        let pos = pick_nudge
            .get(&part)
            .copied()
            .unwrap_or_default()
            .apply_point(mount(part), pivot(part));
        sockets.push((
            format!("{}Mount", part.label()),
            part,
            pos,
            carrier(base_ch, base_an, part),
        ));
    }
    let globals = base_ch.skeleton.global_bind_matrices();
    let mut weapon_sockets = Vec::new();
    for (name, part, position, carrier) in sockets {
        let bone = match carrier {
            Carrier::Bone(b) => b,
            Carrier::Vertices(_) => 0,
        };
        let nudge = pick_nudge.get(&part).copied().unwrap_or_default();
        let forward = nudge.apply_normal(base_axes[0]);
        let up = nudge.apply_normal(base_axes[1]);
        let bind = globals
            .get(bone as usize)
            .copied()
            .unwrap_or(crate::ir::math::IDENTITY);
        let m = crate::ir::math::mat4_inverse(bind);
        let inv = [[m[0], m[4], m[8]], [m[1], m[5], m[9]], [m[2], m[6], m[10]]];
        // Remove scale and shear from the local socket axes.
        let x = math::normalize(mul(&inv, forward)).unwrap_or(forward);
        let y = math::normalize(cross(mul(&inv, up), x)).unwrap_or(cross(up, forward));
        // A muzzle the weapon already has in the right place stays as shipped.
        let mut shipped = out.character.mesh.sockets.iter();
        if !shipped.any(|s| s.name.eq_ignore_ascii_case(&name)) {
            out.character.mesh.sockets.push(IrSocket {
                name: name.clone(),
                bone,
                translation: math::add(mul(&inv, position), [m[12], m[13], m[14]]),
                rotation: quat_from_m3(&transpose(&[x, y, cross(x, y)])),
            });
        }
        weapon_sockets.push(WeaponSocket {
            name,
            part,
            bone: base_ch
                .skeleton
                .bones
                .get(bone as usize)
                .map(|b| b.name.clone())
                .unwrap_or_default(),
            position,
            forward,
            up,
        });
    }
    out.character.sync_mesh_skeleton();

    let fire_modes = fire_modes(recipe, base, projectiles, &mut out)?;
    let mut parts = assignment;
    parts.retain(|p, _| present.contains(p));
    Ok(MixedWeapon {
        name: recipe.name.clone(),
        closure: out,
        parts,
        sockets: weapon_sockets,
        fire_modes,
    })
}

fn list(parts: &BTreeSet<WeaponPart>) -> String {
    parts
        .iter()
        .map(|p| p.label())
        .collect::<Vec<_>>()
        .join(", ")
}

/// What carries a part placed where the base's `part` is.
fn carrier(base: &IrCharacter, an: &WeaponAnalysis, part: WeaponPart) -> Carrier {
    let mesh = &base.mesh;
    let tris_of = |p: WeaponPart| -> Vec<usize> {
        (0..an.triangle_parts.len())
            .filter(|&t| an.triangle_parts[t] == p)
            .collect()
    };
    let mut tris = tris_of(part);
    if tris.is_empty() {
        tris = tris_of(WeaponPart::Body);
    }
    if tris.is_empty() {
        tris = (0..an.triangle_parts.len()).collect();
    }
    if !mesh.morph_targets.is_empty() {
        let mut verts: Vec<usize> = tris
            .iter()
            .flat_map(|&t| mesh.indices[t * 3..t * 3 + 3].iter().map(|&i| i as usize))
            .collect();
        verts.sort_unstable();
        verts.dedup();
        return Carrier::Vertices(verts);
    }
    let mut weight: BTreeMap<u32, f32> = BTreeMap::new();
    for &t in &tris {
        for &vi in &mesh.indices[t * 3..t * 3 + 3] {
            for inf in &mesh.vertices[vi as usize].influences {
                *weight.entry(inf.bone).or_default() += inf.weight;
            }
        }
    }
    Carrier::Bone(
        weight
            .into_iter()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map_or(0, |(b, _)| b),
    )
}

/// Give the vertices appended from `first_new` on morph deltas that follow
/// the carrier vertices rigidly through every base frame.
fn follow_carrier(
    out: &mut CharacterClosure,
    base: &crate::ir::IrSkeletalMesh,
    carrier: &Carrier,
    first_new: usize,
) {
    let mesh = &mut out.character.mesh;
    let count = mesh.vertices.len();
    let Carrier::Vertices(verts) = carrier else {
        for m in &mut mesh.morph_targets {
            m.position_deltas.resize(count, [0.0; 3]);
        }
        return;
    };
    let rest: Vec<V3> = verts
        .iter()
        .filter_map(|&v| base.vertices.get(v).map(|x| x.position))
        .collect();
    for (k, target) in base.morph_targets.iter().enumerate() {
        let posed: Vec<V3> = verts
            .iter()
            .filter_map(|&v| {
                let p = base.vertices.get(v)?.position;
                Some(math::add(
                    p,
                    target.position_deltas.get(v).copied().unwrap_or([0.0; 3]),
                ))
            })
            .collect();
        let fit = rigid_fit(&rest, &posed);
        let deltas = &mut mesh.morph_targets[k].position_deltas;
        deltas.resize(count, [0.0; 3]);
        for (d, v) in deltas[first_new..]
            .iter_mut()
            .zip(&mesh.vertices[first_new..])
        {
            *d = sub(fit.apply(v.position), v.position);
        }
    }
}

struct ClipVert {
    position: V3,
    normal: V3,
    uv: [f32; 2],
    t: f32,
    w: [f32; 3],
}

fn lerp_clip_vert(a: &ClipVert, b: &ClipVert, u: f32, cut_t: f32) -> ClipVert {
    let lerp3 = |p: V3, q: V3| {
        [
            p[0] + (q[0] - p[0]) * u,
            p[1] + (q[1] - p[1]) * u,
            p[2] + (q[2] - p[2]) * u,
        ]
    };
    let nraw = lerp3(a.normal, b.normal);
    let nlen = (nraw[0] * nraw[0] + nraw[1] * nraw[1] + nraw[2] * nraw[2]).sqrt();
    let normal = if nlen > 1e-6 {
        [nraw[0] / nlen, nraw[1] / nlen, nraw[2] / nlen]
    } else {
        a.normal
    };
    ClipVert {
        position: lerp3(a.position, b.position),
        normal,
        uv: [
            a.uv[0] + (b.uv[0] - a.uv[0]) * u,
            a.uv[1] + (b.uv[1] - a.uv[1]) * u,
        ],
        t: cut_t,
        w: lerp3(a.w, b.w),
    }
}

fn clip_poly_halfspace(poly: Vec<ClipVert>, cut_t: f32, keep_ge: bool) -> Vec<ClipVert> {
    if poly.is_empty() {
        return poly;
    }
    let inside = |t: f32| if keep_ge { t >= cut_t } else { t <= cut_t };
    let intersect = |a: &ClipVert, b: &ClipVert| {
        let dt = b.t - a.t;
        let u = if dt.abs() < 1e-6 {
            0.5
        } else {
            ((cut_t - a.t) / dt).clamp(0.0, 1.0)
        };
        lerp_clip_vert(a, b, u, cut_t)
    };
    let mut out = Vec::with_capacity(poly.len() + 1);
    let n = poly.len();
    for i in 0..n {
        let cur = &poly[i];
        let prev = &poly[(i + n - 1) % n];
        let cur_in = inside(cur.t);
        let prev_in = inside(prev.t);
        if cur_in != prev_in {
            out.push(intersect(prev, cur));
        }
        if cur_in {
            out.push(ClipVert {
                position: cur.position,
                normal: cur.normal,
                uv: cur.uv,
                t: cur.t,
                w: cur.w,
            });
        }
    }
    out
}

fn blend_influences(verts: [&IrVertex; 3], w: [f32; 3]) -> Vec<IrInfluence> {
    let mut by_bone: Vec<(u32, f32)> = Vec::new();
    for (j, v) in verts.into_iter().enumerate() {
        if w[j] <= 1e-6 {
            continue;
        }
        for inf in &v.influences {
            let bw = inf.weight * w[j];
            if bw <= 0.0 {
                continue;
            }
            if let Some(entry) = by_bone.iter_mut().find(|(b, _)| *b == inf.bone) {
                entry.1 += bw;
            } else {
                by_bone.push((inf.bone, bw));
            }
        }
    }
    by_bone.sort_by(|a, b| b.1.total_cmp(&a.1));
    by_bone.truncate(4);
    let sum: f32 = by_bone.iter().map(|x| x.1).sum();
    if sum > 1e-6 {
        by_bone
            .into_iter()
            .map(|(bone, weight)| IrInfluence {
                bone,
                weight: weight / sum,
            })
            .collect()
    } else {
        verts[0].influences.clone()
    }
}

fn resolve_weapon_slot(
    out: &mut CharacterClosure,
    src: &CharacterClosure,
    slot_map: &mut HashMap<usize, usize>,
    src_slot: usize,
) -> usize {
    *slot_map.entry(src_slot).or_insert_with(|| {
        let mesh = &src.character.mesh;
        let new = out.character.mesh.materials.len();
        let mut m = mesh.materials.get(src_slot).copied().unwrap_or_default();
        m.skin_index = new as i32;
        out.character.mesh.materials.push(m);
        out.materials
            .push(src.materials.get(src_slot).cloned().flatten());
        out.textures
            .push(src.textures.get(src_slot).cloned().flatten());
        out.normal_textures
            .push(src.normal_textures.get(src_slot).cloned().flatten());
        out.emissive_textures
            .push(src.emissive_textures.get(src_slot).cloned().flatten());
        out.reflections
            .push(src.reflections.get(src_slot).cloned().flatten());
        new
    })
}

/// Append triangles of `src` matching `parts_to_emit` (with Sutherland-Hodgman
/// plane clipping on non-bone geometric triangles when `clip_min_t`/`clip_max_t`
/// is set). Returns `(out_vertex, src_vertex_indices, barycentric_weights)` for
/// every newly created output vertex.
#[allow(clippy::too_many_arguments)]
fn append_clipped_triangles(
    out: &mut CharacterClosure,
    src: &CharacterClosure,
    an: &WeaponAnalysis,
    parts_to_emit: &[WeaponPart],
    exclude_parts: &[WeaponPart],
    clip_min_t: Option<f32>,
    clip_max_t: Option<f32>,
    slot_map: &mut HashMap<usize, usize>,
    by_slot: &mut BTreeMap<usize, Vec<u32>>,
    map: impl Fn(&IrVertex) -> IrVertex,
) -> Vec<(usize, [usize; 3], [f32; 3])> {
    let mesh = &src.character.mesh;
    let tri_slot = crate::mixer::part::triangle_slots(mesh);
    let mut remap = vec![None; mesh.vertices.len()];
    let mut emitted = Vec::new();
    let has_clip = clip_min_t.is_some() || clip_max_t.is_some();

    for (t, &part) in an.triangle_parts.iter().enumerate() {
        let is_boned = an.bone_hint.get(t).copied().flatten().is_some();
        // A bone hint disables the geometric cut for that end of the body.
        let uncut_end = parts_to_emit.contains(&WeaponPart::Body)
            && ((part == WeaponPart::Barrel && clip_max_t.is_none())
                || (part == WeaponPart::Stock && clip_min_t.is_none()));
        if is_boned || !has_clip || uncut_end {
            if !parts_to_emit.contains(&part) {
                continue;
            }
        } else if part == WeaponPart::Hands || exclude_parts.contains(&part) {
            continue;
        }
        let tri = &mesh.indices[t * 3..t * 3 + 3];
        if tri.iter().any(|&i| i as usize >= mesh.vertices.len()) {
            continue;
        }
        let (vi0, vi1, vi2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        let [v0, v1, v2] = [
            &mesh.vertices[vi0],
            &mesh.vertices[vi1],
            &mesh.vertices[vi2],
        ];
        let t0 = an.frame.to_frame(v0.position)[0];
        let t1 = an.frame.to_frame(v1.position)[0];
        let t2 = an.frame.to_frame(v2.position)[0];
        let inside_all = has_clip
            && !is_boned
            && clip_min_t.is_none_or(|m| t0 >= m && t1 >= m && t2 >= m)
            && clip_max_t.is_none_or(|m| t0 <= m && t1 <= m && t2 <= m);

        if is_boned || !has_clip || inside_all {
            let slot = resolve_weapon_slot(out, src, slot_map, tri_slot[t]);
            for &vi in &[vi0, vi1, vi2] {
                let dst = *remap[vi].get_or_insert_with(|| {
                    let idx = out.character.mesh.add_vertex(map(&mesh.vertices[vi])) as usize;
                    emitted.push((idx, [vi, vi, vi], [1.0, 0.0, 0.0]));
                    idx
                });
                by_slot.entry(slot).or_default().push(dst as u32);
            }
            continue;
        }

        let mut poly = vec![
            ClipVert {
                position: v0.position,
                normal: v0.normal,
                uv: v0.uv,
                t: t0,
                w: [1.0, 0.0, 0.0],
            },
            ClipVert {
                position: v1.position,
                normal: v1.normal,
                uv: v1.uv,
                t: t1,
                w: [0.0, 1.0, 0.0],
            },
            ClipVert {
                position: v2.position,
                normal: v2.normal,
                uv: v2.uv,
                t: t2,
                w: [0.0, 0.0, 1.0],
            },
        ];
        if let Some(m) = clip_min_t {
            poly = clip_poly_halfspace(poly, m, true);
        }
        if let Some(m) = clip_max_t {
            poly = clip_poly_halfspace(poly, m, false);
        }
        if poly.len() < 3 {
            continue;
        }
        let slot = resolve_weapon_slot(out, src, slot_map, tri_slot[t]);
        let mut poly_dst: Vec<Option<u32>> = vec![None; poly.len()];
        for k in 1..poly.len() - 1 {
            let e1 = sub(poly[k].position, poly[0].position);
            let e2 = sub(poly[k + 1].position, poly[0].position);
            let c = cross(e1, e2);
            if c[0] * c[0] + c[1] * c[1] + c[2] * c[2] < 1e-16 {
                continue;
            }
            for &pi in &[0, k, k + 1] {
                let dst = *poly_dst[pi].get_or_insert_with(|| {
                    let cv = &poly[pi];
                    let raw_v = IrVertex {
                        position: cv.position,
                        normal: cv.normal,
                        uv: cv.uv,
                        influences: blend_influences([v0, v1, v2], cv.w),
                    };
                    let idx = out.character.mesh.add_vertex(map(&raw_v)) as usize;
                    emitted.push((idx, [vi0, vi1, vi2], cv.w));
                    idx as u32
                });
                by_slot.entry(slot).or_default().push(dst);
            }
        }
    }
    emitted
}

/// Merge each fire mode's numbers: base weapon class, projectile, overrides.
fn fire_modes(
    recipe: &WeaponRecipe,
    base: &LoadedWeapon,
    projectiles: &HashMap<String, LoadedProjectile>,
    out: &mut CharacterClosure,
) -> Result<Vec<MixedFireMode>> {
    let original = base
        .class_info
        .as_ref()
        .map(|c| c.fire_modes.clone())
        .unwrap_or_default();
    let mut modes = Vec::new();
    // Recipe picks replace the base's mode of the same name; modes the recipe
    // does not mention keep firing as shipped.
    let mut picks: Vec<FireModePick> = original
        .iter()
        .map(|m| FireModePick {
            mode: m.mode.clone(),
            projectile: None,
            overrides: BTreeMap::new(),
        })
        .collect();
    for mut pick in recipe.fire_modes.iter().cloned() {
        if pick.mode.eq_ignore_ascii_case("primary") || pick.mode.eq_ignore_ascii_case("alt") {
            pick.mode.make_ascii_lowercase();
        }
        match picks.iter_mut().find(|p| p.mode == pick.mode) {
            Some(slot) => *slot = pick,
            None => picks.push(pick),
        }
    }
    for pick in &picks {
        let shipped = original.iter().find(|m| m.mode == pick.mode);
        let mut properties = shipped.map(|m| m.properties.clone()).unwrap_or_default();
        let mut mode = MixedFireMode {
            mode: pick.mode.clone(),
            projectile: pick.projectile.clone(),
            projectile_class: shipped.and_then(|m| m.projectile_class.clone()),
            instant_hit: shipped.is_some_and(|m| m.instant_hit),
            properties: BTreeMap::new(),
            effects: BTreeMap::new(),
        };
        if let Some(id) = &pick.projectile {
            let p = projectiles.get(id).ok_or_else(|| {
                ParseError::Unsupported(format!(
                    "fire mode `{}` references unknown projectile `{id}`",
                    pick.mode
                ))
            })?;
            properties.extend(p.profile.properties.clone());
            mode.projectile_class = p.profile.class.clone();
            mode.instant_hit = false;
            mode.effects = p.profile.effects.clone();
            if !p.profile.effects.is_empty() {
                out.report.note(
                    FidelitySeverity::Warning,
                    "effects",
                    format!(
                        "{} fire: {} effect reference(s) of {id} are listed in weapon.json, not converted",
                        pick.mode,
                        p.profile.effects.len()
                    ),
                );
            }
            if let Some(note) = &p.mesh_note {
                out.report.note(
                    FidelitySeverity::Warning,
                    "projectile",
                    format!("{id}: {note}"),
                );
            }
        }
        if let Some(class) = shipped.and_then(|m| m.unreadable.as_ref()) {
            if pick.projectile.is_none() {
                out.report.note(
                    FidelitySeverity::Warning,
                    "fire mode",
                    format!(
                        "{} fire class {class} could not be read; its projectile and numbers are unknown",
                        pick.mode
                    ),
                );
            }
        }
        properties.extend(pick.overrides.clone());
        mode.properties = properties;
        modes.push(mode);
    }
    Ok(modes)
}

/// Write the weapon folder: `<Name>.gltf` (+ `.bin`, `textures/`), each
/// paired projectile under `projectiles/<id>/`, the recipe, and
/// `weapon.json` (parts, sockets, fire modes, report). Returns the files
/// written, relative to `dir`.
pub fn write_weapon_folder(
    dir: &Path,
    recipe: &WeaponRecipe,
    weapon: &MixedWeapon,
    projectiles: &HashMap<String, LoadedProjectile>,
) -> Result<Vec<PathBuf>> {
    write_weapon_folder_checked(dir, recipe, weapon, projectiles, None)
}

/// Refuse to overwrite the source recipe, including through a linked directory.
pub fn write_weapon_folder_checked(
    dir: &Path,
    recipe: &WeaponRecipe,
    weapon: &MixedWeapon,
    projectiles: &HashMap<String, LoadedProjectile>,
    input: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    let files = if let Some(input) = input {
        // Resolve paths like "new/.." before checking destination aliases.
        std::fs::create_dir_all(dir)?;
        weapon_export_payloads(dir, input, recipe, weapon, projectiles)?
    } else {
        weapon_payloads(recipe, weapon, projectiles)?
    };
    for (rel, bytes) in &files {
        let dest = dir.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        crate::files::write_atomic(&dest, bytes)?;
    }
    Ok(files.into_iter().map(|(p, _)| p).collect())
}

/// Rebase the original recipe and check every destination before writing.
pub fn weapon_export_payloads(
    dir: &Path,
    input: &Path,
    recipe: &WeaponRecipe,
    weapon: &MixedWeapon,
    projectiles: &HashMap<String, LoadedProjectile>,
) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    let files = weapon_payloads(&recipe.for_export(input, dir)?, weapon, projectiles)?;
    for (rel, bytes) in &files {
        let dest = dir.join(rel);
        // Rebuilding an exported recipe in place rewrites it unchanged.
        if crate::files::same_file(input, &dest) && std::fs::read(&dest)? != *bytes {
            return Err(ParseError::Unsupported(format!(
                "refusing to overwrite input recipe {}; choose another output folder",
                input.display()
            )));
        }
    }
    Ok(files)
}

/// The files [`write_weapon_folder`] writes, as relative path -> bytes.
pub fn weapon_payloads(
    recipe: &WeaponRecipe,
    weapon: &MixedWeapon,
    projectiles: &HashMap<String, LoadedProjectile>,
) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    use crate::export::encode_texture_png;
    use crate::export::gltf::{closure_texture_files, export_closure};

    let mut files = Vec::new();
    let mut closure_files = |prefix: &Path, name: &str, c: &CharacterClosure| -> Result<String> {
        let bin = format!("{name}.bin");
        let doc = export_closure(c, &bin, "textures")?;
        let gltf = prefix.join(format!("{name}.gltf"));
        files.push((gltf.clone(), doc.json.into_bytes()));
        files.push((prefix.join(&bin), doc.bin));
        for (file, tex) in closure_texture_files(c) {
            files.push((prefix.join("textures").join(file), encode_texture_png(tex)?));
        }
        Ok(gltf.to_string_lossy().replace('\\', "/"))
    };
    let name = crate::export::gltf::sanitize_file_stem(
        &crate::games::sanitize_name(&weapon.name),
        "weapon",
    );
    let mesh = closure_files(Path::new(""), &name, &weapon.closure)?;

    let mut used: Vec<&String> = weapon
        .fire_modes
        .iter()
        .filter_map(|m| m.projectile.as_ref())
        .collect();
    used.sort();
    used.dedup();
    let mut projectile_files = BTreeMap::new();
    let mut directories = BTreeSet::new();
    for id in used {
        let Some(p) = projectiles.get(id) else {
            continue;
        };
        let Some(c) = &p.mesh else { continue };
        let stem =
            crate::export::gltf::sanitize_file_stem(&crate::games::sanitize_name(id), "projectile");
        let mut dir = stem.clone();
        let mut suffix = 1;
        while !directories.insert(dir.to_ascii_lowercase()) {
            dir = format!("{stem}_{suffix}");
            suffix += 1;
        }
        let prefix = Path::new("projectiles").join(dir);
        let proj_name = crate::export::gltf::sanitize_file_stem(
            &crate::games::sanitize_name(&c.character.name),
            "projectile",
        );
        let file = closure_files(&prefix, &proj_name, c)?;
        projectile_files.insert(id.clone(), file);
    }

    let fire_modes: Vec<serde_json::Value> = weapon
        .fire_modes
        .iter()
        .map(|m| {
            serde_json::json!({
                "mode": m.mode,
                "projectile": m.projectile,
                "projectile_mesh": m.projectile.as_ref().and_then(|id| projectile_files.get(id)),
                "projectile_class": m.projectile_class,
                "instant_hit": m.instant_hit,
                "properties": m.properties,
                "effects": m.effects,
            })
        })
        .collect();
    let manifest = serde_json::json!({
        "name": weapon.name,
        "mesh": mesh,
        "units": "Unreal units in the base weapon's mesh space; each socket gives forward and up",
        "parts": weapon.parts,
        "sockets": weapon.sockets,
        "fire_modes": fire_modes,
        "report": weapon.closure.report,
    });
    files.push((
        PathBuf::from("weapon.json"),
        serde_json::to_vec_pretty(&manifest).map_err(|e| ParseError::Unsupported(e.to_string()))?,
    ));
    // Keep the bare WeaponRecipe layout for callers that deserialize it directly.
    #[derive(Serialize)]
    struct ExportRecipe<'a> {
        kind: &'static str,
        #[serde(flatten)]
        recipe: &'a WeaponRecipe,
    }
    files.push((
        PathBuf::from(format!("{name}.recipe.json")),
        serde_json::to_vec_pretty(&ExportRecipe {
            kind: "weapon",
            recipe,
        })
        .map_err(|e| ParseError::Unsupported(e.to_string()))?,
    ));
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{IrBone, IrMeshMaterial};

    /// A rod along +X from 0 to `len`: ten slabs, two triangles each, one
    /// root bone, and optionally one morph frame lifting it by `lift`.
    fn rod(name: &str, len: f32, lift: Option<f32>) -> LoadedWeapon {
        rod_sized(name, len, 1.0, lift)
    }

    fn rod_sized(name: &str, len: f32, thick: f32, lift: Option<f32>) -> LoadedWeapon {
        let mut ch = IrCharacter::new(name);
        ch.skeleton.add_bone(IrBone::new("root", -1));
        let mut lifted = Vec::new();
        for i in 0..10 {
            let (x0, x1) = (len * i as f32 / 10.0, len * (i + 1) as f32 / 10.0);
            let base = ch.mesh.vertices.len() as u32;
            for p in [
                [x0, -thick, 0.0],
                [x1, -thick, 0.0],
                [x1, thick, thick],
                [x0, thick, thick],
            ] {
                let mut v = IrVertex::new(p, [0.0, 0.0]);
                v.influences.push(IrInfluence {
                    bone: 0,
                    weight: 1.0,
                });
                ch.mesh.add_vertex(v);
                lifted.push([0.0, 0.0, lift.unwrap_or(0.0)]);
            }
            ch.mesh.indices.extend([0, 1, 2, 0, 2, 3].map(|k| base + k));
        }
        ch.mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: ch.mesh.indices.len() as u32,
        });
        ch.mesh.materials.push(IrMeshMaterial::default());
        if lift.is_some() {
            let mut m = IrMorphTarget::new("lift");
            m.position_deltas = lifted;
            ch.mesh.morph_targets.push(m);
        }
        ch.sync_mesh_skeleton();
        let mut closure = CharacterClosure::new(
            CharacterSource::Ue1Package {
                path: format!("{name}.u"),
                package_name: name.into(),
                object_name: None,
            },
            ch,
        );
        closure.materials = vec![None];
        closure.textures = vec![None];
        LoadedWeapon {
            id: name.into(),
            closure,
            class_info: None,
        }
    }

    fn recipe(parts: Vec<WeaponPartPick>) -> WeaponRecipe {
        WeaponRecipe {
            name: "Mixed".into(),
            base: "a".into(),
            parts,
            remove: vec![],
            fire_modes: vec![],
            sources: BTreeMap::new(),
            projectiles: BTreeMap::new(),
        }
    }

    #[test]
    fn rod_splits_into_stock_body_and_barrel() {
        let a = analyze(&rod("A", 100.0, None).closure, &WeaponSourceRef::default());
        assert_eq!(a.frame.forward, Axis::PosX);
        // Triangle centres below t = 0.25: slabs 0-1 and one of slab 2.
        assert_eq!(a.part_triangles[&WeaponPart::Stock], 5);
        assert_eq!(a.part_triangles[&WeaponPart::Barrel], 6); // slabs 7-9
        assert!((a.muzzle[0] - 100.0).abs() < 1e-4);
    }

    #[test]
    fn swapped_barrel_lands_on_the_base_and_scales_to_its_length() {
        let sources = HashMap::from([
            ("a".to_string(), rod("A", 100.0, None)),
            ("b".to_string(), rod_sized("B", 50.0, 0.5, None)),
        ]);
        let r = recipe(vec![WeaponPartPick::new("b", vec![WeaponPart::Barrel])]);
        let w = mix_weapon(&r, &sources, &HashMap::new()).unwrap();
        let mesh = &w.closure.character.mesh;
        // A's barrel (6 tris) replaced by B's (6 tris), scaled x2.
        assert_eq!(mesh.indices.len(), 60);
        let muzzle = w.sockets.iter().find(|s| s.name == "Muzzle").unwrap();
        assert!(
            (muzzle.position[0] - 100.0).abs() < 1e-3,
            "{:?}",
            muzzle.position
        );
        assert_eq!(w.parts[&WeaponPart::Barrel], "b");
        assert_eq!(w.closure.materials.len(), 2);
    }

    #[test]
    fn chunky_donor_barrel_shrinks_toward_receiver_seam() {
        let sources = HashMap::from([
            ("a".to_string(), rod_sized("A", 100.0, 1.0, None)),
            ("b".to_string(), rod_sized("B", 100.0, 3.0, None)),
        ]);
        let r = recipe(vec![WeaponPartPick::new("b", vec![WeaponPart::Barrel])]);
        let w = mix_weapon(&r, &sources, &HashMap::new()).unwrap();
        let muzzle = w.sockets.iter().find(|s| s.name == "Muzzle").unwrap();
        // Same weapon length (1.0x), but B is 3x thicker -> seam blend shrinks B toward A's seam.
        assert!(
            muzzle.position[0] > 80.0 && muzzle.position[0] < 92.0,
            "expected barrel shrunk to fit seam, got muzzle {:?}",
            muzzle.position
        );
    }

    #[test]
    fn moved_part_follows_the_base_vertex_animation() {
        let sources = HashMap::from([
            ("a".to_string(), rod("A", 100.0, Some(5.0))),
            ("b".to_string(), rod("B", 80.0, None)),
        ]);
        let r = recipe(vec![WeaponPartPick::new("b", vec![WeaponPart::Barrel])]);
        let w = mix_weapon(&r, &sources, &HashMap::new()).unwrap();
        let mesh = &w.closure.character.mesh;
        let deltas = &mesh.morph_targets[0].position_deltas;
        assert_eq!(deltas.len(), mesh.vertices.len());
        for d in deltas {
            assert!((d[2] - 5.0).abs() < 1e-3 && d[0].abs() < 1e-3, "{d:?}");
        }
    }

    #[test]
    fn overriding_one_fire_mode_keeps_the_others() {
        let mut base = rod("A", 100.0, None);
        base.class_info = Some(WeaponClassInfo {
            class: "Rifle".into(),
            fire_modes: vec![
                FireModeInfo {
                    mode: "primary".into(),
                    ..Default::default()
                },
                FireModeInfo {
                    mode: "alt".into(),
                    instant_hit: true,
                    ..Default::default()
                },
            ],
            references: BTreeMap::new(),
        });
        let sources = HashMap::from([("a".to_string(), base)]);
        let mut r = recipe(vec![]);
        r.fire_modes = vec![FireModePick {
            mode: "alt".into(),
            projectile: None,
            overrides: BTreeMap::from([("damage".to_string(), 7.0)]),
        }];
        let w = mix_weapon(&r, &sources, &HashMap::new()).unwrap();
        let names: Vec<&str> = w.fire_modes.iter().map(|m| m.mode.as_str()).collect();
        assert_eq!(names, ["primary", "alt"]);
        assert!(w.fire_modes[1].instant_hit);
        assert_eq!(w.fire_modes[1].properties["damage"], 7.0);

        r.fire_modes[0] = FireModePick {
            mode: "Primary".into(),
            projectile: None,
            overrides: BTreeMap::from([("fire_rate".into(), 0.125)]),
        };
        let w = mix_weapon(&r, &sources, &HashMap::new()).unwrap();
        assert_eq!(w.fire_modes.len(), 2);
        assert_eq!(w.fire_modes[0].mode, "primary");
        assert_eq!(w.fire_modes[0].properties["fire_rate"], 0.125);
        let files = crate::games::ut2004::weapon_files(&w, "Mixed").unwrap();
        assert!(
            String::from_utf8_lossy(&files[Path::new("Mixed/Classes/MixedFire.uc")])
                .contains("FireRate=0.125")
        );
    }

    #[test]
    fn removed_parts_and_fire_mode_overrides() {
        let sources = HashMap::from([("a".to_string(), rod("A", 100.0, None))]);
        let mut r = recipe(vec![]);
        r.remove = vec![WeaponPart::Stock];
        r.fire_modes = vec![FireModePick {
            mode: "primary".into(),
            projectile: None,
            overrides: BTreeMap::from([("fire_rate".to_string(), 0.5)]),
        }];
        let w = mix_weapon(&r, &sources, &HashMap::new()).unwrap();
        let mesh = &w.closure.character.mesh;
        assert!(!mesh.indices.is_empty());
        let min_x = mesh
            .vertices
            .iter()
            .map(|v| v.position[0])
            .fold(f32::MAX, f32::min);
        let max_x = mesh
            .vertices
            .iter()
            .map(|v| v.position[0])
            .fold(f32::MIN, f32::max);
        assert!(
            (25.0 - 1e-4..=25.0 + 1e-4).contains(&min_x),
            "expected stock cut flush at x=25, got min_x={min_x}"
        );
        assert!((max_x - 100.0).abs() < 1e-3, "max_x={max_x}");
        assert!(!w.parts.contains_key(&WeaponPart::Stock));
        assert_eq!(w.fire_modes[0].properties["fire_rate"], 0.5);

        r.fire_modes[0].projectile = Some("nope".into());
        let err = mix_weapon(&r, &sources, &HashMap::new()).unwrap_err();
        assert!(err.to_string().contains("nope"));
    }

    /// Build a mesh whose triangles span widely across stock (25) and barrel (70) cuts.
    fn straddling_weapon(name: &str, lift: Option<f32>) -> LoadedWeapon {
        let mut ch = IrCharacter::new(name);
        ch.skeleton.add_bone(IrBone::new("root", -1));
        let mut lifted = Vec::new();
        // End slabs define the 0..100 extent, while a middle slab stretches x = 5..95.
        for (x0, x1) in [(0.0f32, 5.0), (5.0, 95.0), (95.0, 100.0)] {
            let base = ch.mesh.vertices.len() as u32;
            for p in [
                [x0, -2.0, 0.0],
                [x1, -2.0, 0.0],
                [x1, 2.0, 2.0],
                [x0, 2.0, 2.0],
            ] {
                let mut v = IrVertex::new(p, [0.0, 0.0]);
                v.normal = [0.0, 0.0, 1.0];
                v.influences.push(IrInfluence {
                    bone: 0,
                    weight: 1.0,
                });
                ch.mesh.add_vertex(v);
                // Delta varies linearly with x so interpolated deltas check out cleanly.
                lifted.push([0.0, 0.0, lift.unwrap_or(0.0) * (p[0] / 100.0)]);
            }
            ch.mesh.indices.extend([0, 1, 2, 0, 2, 3].map(|k| base + k));
        }
        ch.mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: ch.mesh.indices.len() as u32,
        });
        ch.mesh.materials.push(IrMeshMaterial::default());
        if lift.is_some() {
            let mut m = IrMorphTarget::new("lift");
            m.position_deltas = lifted;
            ch.mesh.morph_targets.push(m);
        }
        ch.sync_mesh_skeleton();
        let mut closure = CharacterClosure::new(
            CharacterSource::Ue1Package {
                path: format!("{name}.u"),
                package_name: name.into(),
                object_name: None,
            },
            ch,
        );
        closure.materials = vec![None];
        closure.textures = vec![None];
        LoadedWeapon {
            id: name.into(),
            closure,
            class_info: None,
        }
    }

    #[test]
    fn plane_clipping_removes_long_straddling_barrel_and_stock_spikes() {
        let sources = HashMap::from([
            ("a".to_string(), straddling_weapon("A", Some(10.0))),
            ("b".to_string(), straddling_weapon("B", None)),
            ("c".to_string(), straddling_weapon("C", None)),
        ]);
        // Base keeps Body only; swap Stock & Barrel with straddling meshes.
        let r = recipe(vec![
            WeaponPartPick::new("b", vec![WeaponPart::Stock]),
            WeaponPartPick::new("c", vec![WeaponPart::Barrel]),
        ]);
        let w = mix_weapon(&r, &sources, &HashMap::new()).unwrap();
        let mesh = &w.closure.character.mesh;
        assert!(!mesh.indices.is_empty());
        for (i, v) in mesh.vertices.iter().enumerate() {
            let nlen =
                (v.normal[0] * v.normal[0] + v.normal[1] * v.normal[1] + v.normal[2] * v.normal[2])
                    .sqrt();
            assert!(
                (nlen - 1.0).abs() < 1e-4,
                "vertex {i} non-unit normal {:?}",
                v.normal
            );
            assert!(
                v.position.iter().all(|c| c.is_finite()),
                "vertex {i} non-finite {:?}",
                v.position
            );
        }
        // Section 0 is base Body clipped cleanly to [25, 70] -> never pokes into Stock/Barrel!
        let s0 = &mesh.sections[0];
        let mut bmin = f32::MAX;
        let mut bmax = f32::MIN;
        for &vi in
            &mesh.indices[s0.first_index as usize..(s0.first_index + s0.index_count) as usize]
        {
            let x = mesh.vertices[vi as usize].position[0];
            bmin = bmin.min(x);
            bmax = bmax.max(x);
        }
        assert!(
            bmin >= 25.0 - 1e-4 && bmax <= 70.0 + 1e-4,
            "body must stay clipped inside [25, 70], got [{bmin}, {bmax}]"
        );
        // Morph deltas at the clipped seam vertices (x=25 -> delta.z=2.5, x=70 -> delta.z=7.0).
        let deltas = &mesh.morph_targets[0].position_deltas;
        for &vi in
            &mesh.indices[s0.first_index as usize..(s0.first_index + s0.index_count) as usize]
        {
            let i = vi as usize;
            let x = mesh.vertices[i].position[0];
            if (x - 25.0).abs() < 1e-3 {
                assert!(
                    (deltas[i][2] - 2.5).abs() < 1e-2,
                    "delta at x=25: {:?}",
                    deltas[i]
                );
            }
            if (x - 70.0).abs() < 1e-3 {
                assert!(
                    (deltas[i][2] - 7.0).abs() < 1e-2,
                    "delta at x=70: {:?}",
                    deltas[i]
                );
            }
        }
    }

    #[test]
    fn shared_slot_map_prevents_duplicate_geometry_or_materials() {
        let sources = HashMap::from([
            ("a".to_string(), rod("A", 100.0, None)),
            ("b".to_string(), straddling_weapon("B", None)),
        ]);
        // B supplies both Body and Barrel; A keeps Stock -> B gets 1 material slot & non-overlapping tris.
        let r = recipe(vec![WeaponPartPick::new(
            "b",
            vec![WeaponPart::Body, WeaponPart::Barrel],
        )]);
        let w = mix_weapon(&r, &sources, &HashMap::new()).unwrap();
        let mesh = &w.closure.character.mesh;
        assert_eq!(mesh.materials.len(), 2, "one slot per source");
        let barrel_tris: usize = mesh.sections[1..]
            .iter()
            .map(|s| s.index_count as usize / 3)
            .sum();
        assert!(barrel_tris > 0 && barrel_tris <= 12);
    }

    fn mix_rod(base: LoadedWeapon, r: &WeaponRecipe) -> MixedWeapon {
        mix_weapon(r, &HashMap::from([("a".into(), base)]), &HashMap::new()).unwrap()
    }

    fn gltf(c: &CharacterClosure) -> serde_json::Value {
        let doc = crate::export::gltf::export_closure(c, "mesh.bin", "textures").unwrap();
        serde_json::from_str(&doc.json).unwrap()
    }

    #[test]
    fn base_weapon_keeps_units_and_placement() {
        let mut base = rod("A", 100.0, None);
        let mesh = &mut base.closure.character.mesh;
        mesh.meters_per_uu = crate::ir::METERS_PER_UU_UE1_UE2;
        mesh.legacy_placement = Some(crate::ir::mesh::LegacyMeshPlacement {
            origin: [0.0; 3],
            rotation: [0, 0, 16384],
            scale: [0.5; 3],
        });
        let before = gltf(&base.closure);
        let after = gltf(&mix_rod(base, &recipe(vec![])).closure);
        assert_eq!(
            before["nodes"][0]["rotation"],
            after["nodes"][0]["rotation"]
        );
        assert_eq!(before["accessors"], after["accessors"]);
    }

    #[test]
    fn weapon_slots_keep_all_texture_maps() {
        let mut base = rod("A", 100.0, None);
        let pixel = |name: &str, v| {
            let mut t = crate::ir::IrTexture::new(name);
            t.push_mip(crate::ir::IrTextureMip::new(1, 1, vec![v, 0, 0, 255]).unwrap())
                .unwrap();
            t
        };
        base.closure.textures[0] = Some(pixel("Color", 1));
        base.closure.normal_textures = vec![Some(pixel("Normal", 2))];
        base.closure.emissive_textures = vec![Some(pixel("Glow", 3))];
        base.closure.reflections = vec![Some(crate::ir::IrReflection {
            env: pixel("Sky", 4),
            mask: pixel("Mask", 5),
        })];
        let r = recipe(vec![]);
        let mixed = mix_rod(base, &r);
        assert!(mixed.closure.reflections[0].is_some());
        let doc = gltf(&mixed.closure);
        let files = weapon_payloads(&r, &mixed, &HashMap::new()).unwrap();
        for (key, path) in [
            ("normalTexture", "textures/Normal.png"),
            ("emissiveTexture", "textures/Glow.png"),
        ] {
            let index = doc["materials"][0][key]["index"].as_u64().unwrap() as usize;
            assert_eq!(doc["images"][index]["uri"], path);
            assert!(files.iter().any(|(p, _)| p == Path::new(path)));
        }
    }

    #[test]
    fn repeated_barrel_pick_emits_only_the_final_placement() {
        let sources = HashMap::from([
            ("a".into(), rod("A", 100.0, None)),
            ("b".into(), rod("B", 90.0, None)),
        ]);
        let first = WeaponPartPick::new("b", vec![WeaponPart::Barrel]);
        let mut last = first.clone();
        last.offset[0] = 12.0;
        let single = mix_weapon(&recipe(vec![last.clone()]), &sources, &HashMap::new()).unwrap();
        let double = mix_weapon(&recipe(vec![first, last]), &sources, &HashMap::new()).unwrap();
        assert_eq!(single.closure.character.mesh, double.closure.character.mesh);
        assert_eq!(single.sockets[0].position, double.sockets[0].position);
    }

    #[test]
    fn nudged_base_replaces_old_muzzle() {
        let mut base = rod("A", 100.0, None);
        base.closure.character.mesh.sockets.push(IrSocket {
            name: "Muzzle".into(),
            bone: 0,
            translation: [100.0, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
        });
        let mut pick = WeaponPartPick::new("a", vec![WeaponPart::Barrel]);
        pick.offset[0] = 10.0;
        let w = mix_rod(base, &recipe(vec![pick]));
        assert_eq!(w.sockets[0].position[0], 110.0);
        let doc = gltf(&w.closure);
        let muzzles: Vec<_> = doc["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["name"] == "Muzzle")
            .collect();
        assert_eq!(muzzles.len(), 1);
        assert!((muzzles[0]["translation"][0].as_f64().unwrap() - 1.1).abs() < 0.001);
    }

    #[test]
    fn rotated_barrel_turns_its_socket() {
        let mut pick = WeaponPartPick::new("a", vec![WeaponPart::Barrel]);
        pick.rotation[2] = 90.0;
        let w = mix_rod(rod("A", 100.0, None), &recipe(vec![pick]));
        assert!((w.sockets[0].forward[1] - 1.0).abs() < 1e-5);
        let doc = gltf(&w.closure);
        let rotation = &doc["nodes"][2]["rotation"];
        let q = std::array::from_fn(|i| rotation[i].as_f64().unwrap() as f32);
        let axis = mul(&math::m3_from_quat(q), [1.0, 0.0, 0.0]);
        assert!((axis[2] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn scaled_socket_matches_manifest_in_mesh_space() {
        let mut base = rod("A", 100.0, None);
        base.closure.character.skeleton.bones[0].bind_scale = [2.0; 3];
        let w = mix_rod(base, &recipe(vec![]));
        let local = w.closure.character.mesh.sockets[0].translation;
        assert_eq!(scale(local, 2.0), w.sockets[0].position);
    }

    #[test]
    fn removing_mixed_weight_barrel_removes_both_kinds_of_faces() {
        let mut base = rod("A", 100.0, None);
        let ch = &mut base.closure.character;
        ch.skeleton.add_bone(IrBone::new("Barrel", 0));
        for v in &mut ch.mesh.vertices[36..] {
            v.influences[0].bone = 1;
        }
        let mut r = recipe(vec![]);
        r.remove = vec![WeaponPart::Stock, WeaponPart::Barrel];
        let w = mix_rod(base, &r);
        let mesh = &w.closure.character.mesh;
        assert!(!mesh.indices.is_empty());
        assert!(mesh.vertices.iter().all(|v| v.position[0] <= 70.01));
    }

    #[test]
    fn removing_hands_keeps_the_handle() {
        assert_eq!(parts::bone_name_part("hand_r"), Some(WeaponPart::Hands));
        assert_eq!(parts::bone_name_part("Bone_Handle"), Some(WeaponPart::Grip));
        let mut base = rod("A", 100.0, None);
        let ch = &mut base.closure.character;
        ch.skeleton.add_bone(IrBone::new("Bone_Handle", 0));
        for v in &mut ch.mesh.vertices[12..16] {
            v.influences[0].bone = 1;
        }
        let mut r = recipe(vec![]);
        r.remove.push(WeaponPart::Hands);
        let w = mix_rod(base, &r);
        assert_eq!(w.closure.character.mesh.indices.len(), 60);
    }

    pub(super) fn temp_dir(name: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("{name}-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn reloading_export_finds_the_original_packages_and_skins() {
        use crate::recipe_file::{resolve_paths, RecipeFile};
        let root = temp_dir("rebase-mix");
        let src = root.join("recipes");
        let out = root.join("out");
        std::fs::create_dir_all(&src).unwrap();
        let input = src.join("r.json");
        let text = r#"{"kind":"weapon","name":"Mixed","base":"a",
            "sources":{"a":{"package":"Gun.ukx","skins":["Skin.utx"]}},
            "projectiles":{"p":{"package":"Bolt.usx","skins":["ut2004:Textures/Bolt.utx"]}}}"#;
        std::fs::write(&input, text).unwrap();
        for name in ["Gun.ukx", "Skin.utx", "Bolt.usx"] {
            std::fs::write(src.join(name), []).unwrap();
        }
        let r = RecipeFile::parse(text).unwrap().weapon().unwrap();
        let w = mix_rod(rod("A", 100.0, None), &r);
        write_weapon_folder_checked(&out, &r, &w, &HashMap::new(), Some(&input)).unwrap();
        let mut file =
            RecipeFile::parse(&std::fs::read_to_string(out.join("Mixed.recipe.json")).unwrap())
                .unwrap();
        assert_eq!(
            file.weapon().unwrap().projectiles["p"].skins,
            r.projectiles["p"].skins
        );
        let game = crate::games::GameInstall {
            game: crate::games::Game::Ut2004,
            root: root.join("Game"),
        };
        resolve_paths(&mut file, &out, &[game]).unwrap();
        let saved = file.weapon().unwrap();
        for p in [
            &saved.sources["a"].package,
            &saved.sources["a"].skins[0],
            &saved.projectiles["p"].package,
        ] {
            assert_eq!(
                p.canonicalize().unwrap(),
                src.join(p.file_name().unwrap()).canonicalize().unwrap()
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn export_refuses_to_replace_input_recipe_before_writing() {
        let dir = temp_dir("recipe-collision");
        let input = dir.join("Mixed.recipe.json");
        let r = recipe(vec![]);
        let original = serde_json::to_vec(&serde_json::json!({
            "unrealizer_recipe": 1, "kind": "weapon", "meta": {"title": "Mixed", "author": "Alice"}, "recipe": r,
        })).unwrap();
        std::fs::write(&input, &original).unwrap();
        let w = mix_rod(rod("A", 100.0, None), &r);
        let err =
            write_weapon_folder_checked(&dir.join("."), &r, &w, &HashMap::new(), Some(&input))
                .unwrap_err();
        assert!(err.to_string().contains("input recipe"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert!(write_weapon_folder_checked(
            &dir.join("new/.."),
            &r,
            &w,
            &HashMap::new(),
            Some(&input)
        )
        .is_err());
        assert_eq!(std::fs::read(&input).unwrap(), original);
        assert!(!dir.join("Mixed.gltf").exists());
        // The exported recipe rebuilds into its own folder.
        std::fs::remove_file(&input).unwrap();
        for source in [dir.join("new.json"), input.clone()] {
            std::fs::write(&source, serde_json::to_vec(&r).unwrap()).unwrap();
            if source == input {
                let files = weapon_payloads(&r, &w, &HashMap::new()).unwrap();
                let (_, bytes) = files.iter().find(|(p, _)| input.ends_with(p)).unwrap();
                std::fs::write(&source, bytes).unwrap();
            }
            write_weapon_folder_checked(&dir, &r, &w, &HashMap::new(), Some(&source)).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn remove_only_export_is_still_a_weapon_recipe() {
        let mut r = recipe(vec![]);
        r.remove.push(WeaponPart::Stock);
        let w = mix_rod(rod("A", 100.0, None), &r);
        let files = weapon_payloads(&r, &w, &HashMap::new()).unwrap();
        let (_, bytes) = files
            .iter()
            .find(|(p, _)| p == Path::new("Mixed.recipe.json"))
            .unwrap();
        let file =
            crate::recipe_file::RecipeFile::parse(std::str::from_utf8(bytes).unwrap()).unwrap();
        assert_eq!(file.weapon().unwrap(), r);
        assert_eq!(serde_json::from_slice::<WeaponRecipe>(bytes).unwrap(), r);
    }

    #[test]
    fn colliding_projectile_ids_get_distinct_meshes() {
        let mut r = recipe(vec![]);
        let mut projectiles = HashMap::new();
        for (mode, id, len) in [("primary", "red-bolt", 10.0), ("alt", "RED_bolt", 20.0)] {
            r.fire_modes.push(FireModePick {
                mode: mode.into(),
                projectile: Some(id.into()),
                overrides: BTreeMap::new(),
            });
            projectiles.insert(
                id.to_string(),
                LoadedProjectile {
                    id: id.into(),
                    profile: Default::default(),
                    mesh: Some(rod("Bolt", len, None).closure),
                    mesh_note: None,
                },
            );
        }
        let sources = HashMap::from([("a".into(), rod("A", 100.0, None))]);
        let w = mix_weapon(&r, &sources, &projectiles).unwrap();
        let files: HashMap<_, _> = weapon_payloads(&r, &w, &projectiles)
            .unwrap()
            .into_iter()
            .collect();
        let doc: serde_json::Value =
            serde_json::from_slice(&files[Path::new("weapon.json")]).unwrap();
        let [a, b] =
            [0, 1].map(|i| Path::new(doc["fire_modes"][i]["projectile_mesh"].as_str().unwrap()));
        assert!(!a
            .to_str()
            .unwrap()
            .eq_ignore_ascii_case(b.to_str().unwrap()));
        assert!(files.contains_key(a) && files.contains_key(b));
        assert_ne!(
            files[&a.with_extension("bin")],
            files[&b.with_extension("bin")]
        );
    }

    #[test]
    fn recipe_round_trips_as_json() {
        let mut r = recipe(vec![WeaponPartPick {
            source: "b".into(),
            parts: vec![WeaponPart::Barrel, WeaponPart::Scope],
            scale: 1.25,
            ..Default::default()
        }]);
        r.sources.insert(
            "b".into(),
            WeaponSourceRef {
                package: "Botpack.u".into(),
                class: Some("UT_Eightball".into()),
                forward: Some(Axis::NegY),
                ..Default::default()
            },
        );
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains("\"scope\"") && json.contains("\"-y\""));
        assert!(!json.contains("\"offset\""));
        assert_eq!(serde_json::from_str::<WeaponRecipe>(&json).unwrap(), r);
    }

    #[test]
    fn weapon_part_nudge_moves_barrel_and_muzzle() {
        let sources = HashMap::from([
            ("a".to_string(), rod("A", 100.0, None)),
            ("b".to_string(), rod_sized("B", 50.0, 0.5, None)),
        ]);
        let r = recipe(vec![WeaponPartPick {
            source: "b".into(),
            parts: vec![WeaponPart::Barrel],
            scale: 1.0,
            offset: [15.0, 2.0, -3.0],
            rotation: [0.0, 0.0, 0.0],
        }]);
        let w = mix_weapon(&r, &sources, &HashMap::new()).unwrap();
        let muzzle = w.sockets.iter().find(|s| s.name == "Muzzle").unwrap();
        assert!(
            (muzzle.position[0] - 115.0).abs() < 1e-3,
            "{:?}",
            muzzle.position
        );
        assert!(
            (muzzle.position[1] - 2.0).abs() < 1e-3,
            "{:?}",
            muzzle.position
        );
        assert!(
            (muzzle.position[2] - (0.5 - 3.0)).abs() < 1e-3,
            "{:?}",
            muzzle.position
        );
    }

    #[test]
    fn body_nudge_moves_attached_part_mounts() {
        let sources = HashMap::from([
            ("a".to_string(), rod("A", 100.0, None)),
            ("b".to_string(), rod("B", 50.0, None)),
        ]);
        let r = recipe(vec![
            WeaponPartPick {
                source: "b".into(),
                parts: vec![WeaponPart::Body],
                scale: 2.0,
                offset: [10.0, 0.0, 0.0],
                rotation: [0.0; 3],
            },
            WeaponPartPick::new("a", vec![WeaponPart::Barrel]),
        ]);
        let w = mix_weapon(&r, &sources, &HashMap::new()).unwrap();
        let muzzle = w.sockets.iter().find(|s| s.name == "Muzzle").unwrap();
        // Scaled Body doubles distance from Body center (47.5) to Barrel mount (70 -> 92.5),
        // then +10 Body offset shifts barrel+muzzle to > 130 X.
        assert!(muzzle.position[0] > 130.0, "{:?}", muzzle.position);
    }
}
