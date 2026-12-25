// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Splitting a weapon mesh into parts (stock, body, barrel, scope, grip,
//! magazine, and the arms that 1st-person meshes carry) and finding where
//! each part attaches.
//!
//! Weapon meshes are not authored in parts, so a part is a set of triangles:
//!
//! 1. **Bone names.** A triangle whose skin weight sits mostly on a bone named
//!    like a part (`Barrel`, `Bone_Scope`, `Bip01 R Hand`, ...) is that part.
//! 2. **Geometry.** Every other triangle is placed by its centre in the
//!    weapon's frame: along the forward axis (0 = rear, 1 = muzzle) the rear
//!    is the stock and the front the barrel; in between, triangles high up
//!    are the scope and low ones the grip (rear half) or magazine (front
//!    half). [`SplitRule`] holds the thresholds.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use super::math::{add, cross, dot, scale, sub, V3};
use crate::ir::{IrSkeletalMesh, IrSkeleton};
use crate::mixer::rig::tokenize;

/// One part of a weapon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WeaponPart {
    /// Receiver / frame: everything no other part claims.
    Body,
    Barrel,
    Stock,
    Scope,
    Grip,
    Magazine,
    /// Arms and hands baked into a 1st-person mesh (UT2004 `*_1st`).
    Hands,
}

impl WeaponPart {
    pub const ALL: [WeaponPart; 7] = [
        WeaponPart::Body,
        WeaponPart::Barrel,
        WeaponPart::Stock,
        WeaponPart::Scope,
        WeaponPart::Grip,
        WeaponPart::Magazine,
        WeaponPart::Hands,
    ];

    pub fn label(self) -> &'static str {
        match self {
            WeaponPart::Body => "Body",
            WeaponPart::Barrel => "Barrel",
            WeaponPart::Stock => "Stock",
            WeaponPart::Scope => "Scope",
            WeaponPart::Grip => "Grip",
            WeaponPart::Magazine => "Magazine",
            WeaponPart::Hands => "Hands",
        }
    }
}

/// A signed mesh axis (`"+x"`, `"-z"`, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Axis {
    #[serde(rename = "+x")]
    PosX,
    #[serde(rename = "-x")]
    NegX,
    #[serde(rename = "+y")]
    PosY,
    #[serde(rename = "-y")]
    NegY,
    #[serde(rename = "+z")]
    PosZ,
    #[serde(rename = "-z")]
    NegZ,
}

impl Axis {
    pub const ALL: [Axis; 6] = [
        Axis::PosX,
        Axis::NegX,
        Axis::PosY,
        Axis::NegY,
        Axis::PosZ,
        Axis::NegZ,
    ];

    pub fn vector(self) -> V3 {
        match self {
            Axis::PosX => [1.0, 0.0, 0.0],
            Axis::NegX => [-1.0, 0.0, 0.0],
            Axis::PosY => [0.0, 1.0, 0.0],
            Axis::NegY => [0.0, -1.0, 0.0],
            Axis::PosZ => [0.0, 0.0, 1.0],
            Axis::NegZ => [0.0, 0.0, -1.0],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Axis::PosX => "+x",
            Axis::NegX => "-x",
            Axis::PosY => "+y",
            Axis::NegY => "-y",
            Axis::PosZ => "+z",
            Axis::NegZ => "-z",
        }
    }

    fn from_index(i: usize, positive: bool) -> Axis {
        match (i, positive) {
            (0, true) => Axis::PosX,
            (0, false) => Axis::NegX,
            (1, true) => Axis::PosY,
            (1, false) => Axis::NegY,
            (2, true) => Axis::PosZ,
            _ => Axis::NegZ,
        }
    }

    fn index(self) -> usize {
        match self {
            Axis::PosX | Axis::NegX => 0,
            Axis::PosY | Axis::NegY => 1,
            Axis::PosZ | Axis::NegZ => 2,
        }
    }
}

/// Thresholds of the geometric split. `t` runs along the weapon from the
/// rear (0) to the muzzle (1); `h` from the bottom (0) to the top (1).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SplitRule {
    /// Triangles with `t` below this are the stock.
    pub stock_end: f32,
    /// Triangles with `t` above this are the barrel.
    pub barrel_start: f32,
    /// Between the two: `h` above this is the scope (1.0 = no scope).
    pub scope_above: f32,
    /// Between the two: `h` below this is the grip (rear half of the middle)
    /// or the magazine (front half). 0.0 = neither.
    pub low_below: f32,
}

impl Default for SplitRule {
    fn default() -> Self {
        SplitRule {
            stock_end: 0.25,
            barrel_start: 0.7,
            scope_above: 1.0,
            low_below: 0.3,
        }
    }
}

impl SplitRule {
    pub fn is_default(&self) -> bool {
        *self == SplitRule::default()
    }

    fn classify(&self, t: f32, h: f32) -> WeaponPart {
        if t < self.stock_end {
            WeaponPart::Stock
        } else if t > self.barrel_start {
            WeaponPart::Barrel
        } else if h > self.scope_above {
            WeaponPart::Scope
        } else if h < self.low_below {
            if t < (self.stock_end + self.barrel_start) / 2.0 {
                WeaponPart::Grip
            } else {
                WeaponPart::Magazine
            }
        } else {
            WeaponPart::Body
        }
    }
}

/// The part a bone's name says it belongs to, if any.
pub fn bone_name_part(name: &str) -> Option<WeaponPart> {
    let tokens = tokenize(name);
    let has = |words: &[&str]| {
        tokens
            .iter()
            .any(|t| words.iter().any(|w| t.starts_with(w)))
    };
    if has(&["handle"]) {
        Some(WeaponPart::Grip)
    } else if has(&[
        "hand", "arm", "finger", "thumb", "clavicle", "forearm", "palm", "wrist", "elbow", "spine",
        "neck", "head", "pelvis",
    ]) {
        Some(WeaponPart::Hands)
    } else if has(&["scope", "sight", "zoom", "lens"]) {
        Some(WeaponPart::Scope)
    } else if has(&["stock", "butt"]) {
        Some(WeaponPart::Stock)
    } else if has(&["barrel", "muzzle", "nozzle", "spin"]) {
        Some(WeaponPart::Barrel)
    } else if has(&["mag", "clip", "ammo", "drum", "canister", "cylinder"]) {
        Some(WeaponPart::Magazine)
    } else if has(&["grip", "trigger"]) {
        Some(WeaponPart::Grip)
    } else {
        None
    }
}

/// Is `name` (a bone or socket) a muzzle / fire point?
pub fn is_muzzle_name(name: &str) -> bool {
    let tokens = tokenize(name);
    if tokens
        .iter()
        .any(|t| matches!(t.as_str(), "eject" | "shell" | "casing"))
    {
        return false;
    }
    tokens.iter().any(|t| {
        matches!(
            t.as_str(),
            "muzzle"
                | "flash"
                | "tip"
                | "tip2"
                | "fire"
                | "mf"
                | "muzzleflash"
                | "muzzleflashsocket"
                | "barrelend"
                | "weaponpoint"
        ) || (t.starts_with("flash") && !t.contains("light"))
    })
}

/// Is `name` (a bone or socket) a rear stock / grip / hand carrier?
pub fn is_rear_name(name: &str) -> bool {
    let tokens = tokenize(name);
    tokens.iter().any(|t| {
        [
            "stock",
            "butt",
            "grip",
            "handle",
            "trigger",
            "lefthand",
            "righthand",
            "hand",
            "arm",
            "forearm",
            "wrist",
        ]
        .iter()
        .any(|w| t.starts_with(w))
    })
}

/// Per-bone part from names, with `overrides` (exact bone name -> part)
/// taking precedence.
pub fn bone_parts(
    skeleton: &IrSkeleton,
    overrides: &HashMap<String, WeaponPart>,
) -> Vec<Option<WeaponPart>> {
    skeleton
        .bones
        .iter()
        .map(|b| {
            overrides
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&b.name))
                .map(|(_, &p)| p)
                .or_else(|| bone_name_part(&b.name))
        })
        .collect()
}

/// An axis box in frame coordinates (`[t, h, s]`, unnormalized).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct FrameBox {
    pub min: V3,
    pub max: V3,
}

impl FrameBox {
    fn empty() -> FrameBox {
        FrameBox {
            min: [f32::MAX; 3],
            max: [f32::MIN; 3],
        }
    }

    fn grow(&mut self, c: V3) {
        for (k, v) in c.into_iter().enumerate() {
            self.min[k] = self.min[k].min(v);
            self.max[k] = self.max[k].max(v);
        }
    }

    fn is_empty(&self) -> bool {
        self.min[0] > self.max[0]
    }

    pub fn center(&self) -> V3 {
        scale(add(self.min, self.max), 0.5)
    }

    pub fn size(&self) -> V3 {
        sub(self.max, self.min)
    }
}

/// The weapon's own axes: forward (towards the muzzle), up, and side
/// (`forward x up`), plus the extent of the weapon (arms excluded).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct WeaponFrame {
    pub forward: Axis,
    pub up: Axis,
    pub extent: FrameBox,
}

impl WeaponFrame {
    pub fn axes(&self) -> [V3; 3] {
        let f = self.forward.vector();
        let u = self.up.vector();
        [f, u, cross(f, u)]
    }

    /// Mesh space -> frame coordinates `[t, h, s]`.
    pub fn to_frame(&self, p: V3) -> V3 {
        let [f, u, s] = self.axes();
        [dot(p, f), dot(p, u), dot(p, s)]
    }

    /// Frame coordinates -> mesh space.
    pub fn to_mesh(&self, c: V3) -> V3 {
        let [f, u, s] = self.axes();
        add(add(scale(f, c[0]), scale(u, c[1])), scale(s, c[2]))
    }

    /// Length along the forward axis.
    pub fn length(&self) -> f32 {
        (self.extent.max[0] - self.extent.min[0]).max(1e-6)
    }

    /// `[t, h]` of a frame point, each 0..1 over the weapon's extent.
    fn normalized(&self, c: V3) -> (f32, f32) {
        let e = &self.extent;
        let n = |k: usize| (c[k] - e.min[k]) / (e.max[k] - e.min[k]).max(1e-6);
        (n(0), n(1))
    }
}

fn mesh_box(mesh: &IrSkeletalMesh, keep: impl Fn(usize) -> bool) -> Option<(V3, V3)> {
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    let mut any = false;
    for (t, tri) in mesh.indices.as_chunks::<3>().0.iter().enumerate() {
        if !keep(t) {
            continue;
        }
        for &vi in tri {
            let Some(v) = mesh.vertices.get(vi as usize) else {
                continue;
            };
            any = true;
            for k in 0..3 {
                lo[k] = lo[k].min(v.position[k]);
                hi[k] = hi[k].max(v.position[k]);
            }
        }
    }
    any.then_some((lo, hi))
}

/// Cross-section diagonal in `[h, s]` of a frame box. Non-zero even for
/// flat planes that still span at least one perpendicular axis.
pub fn cross_diameter(b: &FrameBox) -> f32 {
    let [_, h, s] = b.size();
    (h * h + s * s).sqrt().max(1e-6)
}

fn non_hands_vertices(mesh: &IrSkeletalMesh, tri_hint: &[Option<WeaponPart>]) -> Vec<V3> {
    let not_hands = |t: usize| tri_hint.get(t).copied().flatten() != Some(WeaponPart::Hands);
    let mut out = Vec::new();
    let mut seen = vec![false; mesh.vertices.len()];
    for (t, tri) in mesh.indices.as_chunks::<3>().0.iter().enumerate() {
        if !not_hands(t) {
            continue;
        }
        for &vi in tri {
            if let Some(flag) = seen.get_mut(vi as usize) {
                if !*flag {
                    *flag = true;
                    out.push(mesh.vertices[vi as usize].position);
                }
            }
        }
    }
    if out.is_empty() {
        out = mesh.vertices.iter().map(|v| v.position).collect();
    }
    out
}

/// Pick the weapon's frame. `forward` / `up` override the guesses:
/// prefers horizontal axes when Z is only marginally taller than X/Y, and
/// scores candidate directions by muzzle hint, rear/hands centroid,
/// decisive end taper, grip-pivot asymmetry, and gentle taper before falling
/// back to +X / +.
pub fn detect_frame(
    mesh: &IrSkeletalMesh,
    tri_hint: &[Option<WeaponPart>],
    forward: Option<Axis>,
    up: Option<Axis>,
    muzzle: Option<V3>,
) -> WeaponFrame {
    detect_frame_with_rear(mesh, tri_hint, forward, up, muzzle, None)
}

/// Same as [`detect_frame`], with an optional `rear` centroid (from `Hands`
/// triangles or rear-named bones like `Stock` / `Grip`) pointing away from the muzzle.
pub fn detect_frame_with_rear(
    mesh: &IrSkeletalMesh,
    tri_hint: &[Option<WeaponPart>],
    forward: Option<Axis>,
    up: Option<Axis>,
    muzzle: Option<V3>,
    rear: Option<V3>,
) -> WeaponFrame {
    let not_hands = |t: usize| tri_hint.get(t).copied().flatten() != Some(WeaponPart::Hands);
    let (lo, hi) = mesh_box(mesh, not_hands)
        .or_else(|| mesh_box(mesh, |_| true))
        .unwrap_or(([0.0; 3], [1.0; 3]));
    let size = sub(hi, lo);
    let verts = non_hands_vertices(mesh, tri_hint);
    let forward = forward.unwrap_or_else(|| {
        let max_size = size[0].max(size[1]).max(size[2]).max(1e-6);
        let horiz_max = size[0].max(size[1]);
        let mut a = (0..3)
            .max_by(|&i, &j| size[i].total_cmp(&size[j]))
            .unwrap_or(0);
        // Slightly tilted or tall weapons shouldn't default to Z when X/Y nearly match it.
        if a == 2 && size[2] <= horiz_max * 1.15 {
            a = if size[0] >= size[1] { 0 } else { 1 };
        }
        if let Some(m) = muzzle {
            let muzzle_norm = |k: usize| {
                let s = size[k];
                if s < 1e-6 {
                    0.0
                } else {
                    (m[k] - 0.5 * (lo[k] + hi[k])).abs() / s
                }
            };
            if let Some(best) = (0..3)
                .filter(|&k| size[k] >= 0.80 * max_size)
                .max_by(|&i, &j| muzzle_norm(i).total_cmp(&muzzle_norm(j)))
            {
                if muzzle_norm(best) > 0.25 && muzzle_norm(best) > muzzle_norm(a) + 0.15 {
                    a = best;
                }
            }
        }
        let mid = (lo[a] + hi[a]) / 2.0;
        let positive = if let Some(m) = muzzle.filter(|m| (m[a] - mid).abs() > 0.08 * size[a]) {
            m[a] > mid
        } else if let Some(r) = rear.filter(|r| (r[a] - mid).abs() > 0.08 * size[a]) {
            r[a] < mid
        } else {
            let (b, c) = ((a + 1) % 3, (a + 2) % 3);
            let mut ends = [FrameBox::empty(), FrameBox::empty()];
            for p in &verts {
                let f = (p[a] - lo[a]) / size[a].max(1e-6);
                let end = if f < 0.15 {
                    0
                } else if f > 0.85 {
                    1
                } else {
                    continue;
                };
                ends[end].grow([p[b], p[c], 0.0]);
            }
            let area = |e: &FrameBox| {
                if e.is_empty() {
                    0.0
                } else {
                    let s = e.size();
                    let prod = s[0] * s[1];
                    if prod > 1e-6 {
                        prod
                    } else {
                        (s[0] * s[0] + s[1] * s[1]).sqrt()
                    }
                }
            };
            let (an, ap) = (area(&ends[0]), area(&ends[1]));
            let zero_t = (0.0 - lo[a]) / size[a].max(1e-6);
            if a == 0 {
                // Unreal weapons on X overwhelmingly face +X; wide-muzzle launchers
                // (e.g. Eightball) have ap >> an while extending forward from a
                // rear grip pivot (zero_t < 0.38). Flip to -X only when origin sits
                // forward or a rear-weighted mesh lacks a grip-pivot bias.
                if lo[a] <= 0.0 && hi[a] >= 0.0 && zero_t < 0.38 {
                    true
                } else {
                    !((lo[a] <= 0.0 && hi[a] >= 0.0 && zero_t > 0.62 && ap > an * 2.0)
                        || (an < ap * 0.25 && !(lo[a] <= 0.0 && hi[a] >= 0.0 && zero_t < 0.38)))
                }
            } else if ap < an * 0.45 {
                true
            } else if an < ap * 0.45 {
                false
            } else if lo[a] <= 0.0 && hi[a] >= 0.0 && zero_t < 0.38 {
                true
            } else if lo[a] <= 0.0 && hi[a] >= 0.0 && zero_t > 0.62 {
                false
            } else {
                ap <= an * 1.05
            }
        };
        Axis::from_index(a, positive)
    });
    let up = up
        .filter(|u| u.index() != forward.index())
        .unwrap_or(if forward.index() == 2 {
            Axis::PosX
        } else {
            Axis::PosZ
        });
    let mut frame = WeaponFrame {
        forward,
        up,
        extent: FrameBox::empty(),
    };
    for (t, tri) in mesh.indices.as_chunks::<3>().0.iter().enumerate() {
        if !not_hands(t) {
            continue;
        }
        for &vi in tri {
            if let Some(v) = mesh.vertices.get(vi as usize) {
                let c = frame.to_frame(v.position);
                frame.extent.grow(c);
            }
        }
    }
    if frame.extent.is_empty() {
        frame.extent = FrameBox {
            min: [0.0; 3],
            max: [1.0; 3],
        };
    }
    frame
}

/// The bone-name part of every triangle (`None` = names say nothing): the
/// part holding the most skin weight, if it outweighs unnamed bones.
pub fn triangle_bone_parts(
    mesh: &IrSkeletalMesh,
    bones: &[Option<WeaponPart>],
) -> Vec<Option<WeaponPart>> {
    mesh.indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|tri| {
            let mut weight: BTreeMap<Option<WeaponPart>, f32> = BTreeMap::new();
            for &vi in tri {
                let Some(v) = mesh.vertices.get(vi as usize) else {
                    continue;
                };
                for inf in &v.influences {
                    let part = bones.get(inf.bone as usize).copied().flatten();
                    *weight.entry(part).or_default() += inf.weight;
                }
            }
            weight
                .into_iter()
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .and_then(|(p, _)| p)
        })
        .collect()
}

/// The part of every triangle: its bone-name part, else the geometric split.
pub fn triangle_parts(
    mesh: &IrSkeletalMesh,
    frame: &WeaponFrame,
    bone_hint: &[Option<WeaponPart>],
    rule: &SplitRule,
) -> Vec<WeaponPart> {
    mesh.indices
        .as_chunks::<3>()
        .0
        .iter()
        .enumerate()
        .map(|(t, tri)| {
            if let Some(p) = bone_hint.get(t).copied().flatten() {
                return p;
            }
            let mut c = [0.0; 3];
            for &vi in tri {
                if let Some(v) = mesh.vertices.get(vi as usize) {
                    c = add(c, scale(frame.to_frame(v.position), 1.0 / 3.0));
                }
            }
            let (t, h) = frame.normalized(c);
            rule.classify(t, h)
        })
        .collect()
}

/// Frame-space box of each part present.
pub fn part_boxes(
    mesh: &IrSkeletalMesh,
    frame: &WeaponFrame,
    parts: &[WeaponPart],
) -> BTreeMap<WeaponPart, FrameBox> {
    let mut boxes: BTreeMap<WeaponPart, FrameBox> = BTreeMap::new();
    for (t, tri) in mesh.indices.as_chunks::<3>().0.iter().enumerate() {
        let Some(&part) = parts.get(t) else { continue };
        let b = boxes.entry(part).or_insert_with(FrameBox::empty);
        for &vi in tri {
            if let Some(v) = mesh.vertices.get(vi as usize) {
                b.grow(frame.to_frame(v.position));
            }
        }
    }
    boxes.retain(|_, b| !b.is_empty());
    boxes
}

/// Where `part` meets the rest of the weapon, in frame coordinates: the rear
/// of the barrel, the front of the stock, the bottom of the scope, the top of
/// the grip / magazine. A part the weapon lacks gets the matching point on
/// its body (or on the whole weapon).
pub fn anchor(part: WeaponPart, boxes: &BTreeMap<WeaponPart, FrameBox>, frame: &WeaponFrame) -> V3 {
    let (b, own) = match boxes.get(&part) {
        Some(b) => (*b, true),
        None => (
            boxes
                .get(&WeaponPart::Body)
                .copied()
                .unwrap_or(frame.extent),
            false,
        ),
    };
    let c = b.center();
    match (part, own) {
        (WeaponPart::Barrel, true) => [b.min[0], c[1], c[2]],
        (WeaponPart::Barrel, false) => [b.max[0], c[1], c[2]],
        (WeaponPart::Stock, true) => [b.max[0], c[1], c[2]],
        (WeaponPart::Stock, false) => [b.min[0], c[1], c[2]],
        (WeaponPart::Scope, true) => [c[0], b.min[1], c[2]],
        (WeaponPart::Scope, false) => [c[0], b.max[1], c[2]],
        (WeaponPart::Grip | WeaponPart::Magazine, true) => [c[0], b.max[1], c[2]],
        (WeaponPart::Grip | WeaponPart::Magazine, false) => [c[0], b.min[1], c[2]],
        (WeaponPart::Body | WeaponPart::Hands, _) => c,
    }
}

/// Trim sparse outlier tails (< 5% of triangles across an empty gap) when finding
/// the solid cut-plane `t` of a swapped `Barrel` (rear) or `Stock` (front).
fn dense_cut_t(
    mesh: &IrSkeletalMesh,
    frame: &WeaponFrame,
    parts: &[WeaponPart],
    b: &FrameBox,
    target_part: WeaponPart,
    at_max_t: bool,
) -> f32 {
    let span = b.max[0] - b.min[0];
    if span <= 1e-5 {
        return if at_max_t { b.max[0] } else { b.min[0] };
    }
    const BINS: usize = 10;
    let mut counts = [0usize; BINS];
    let mut tri_min_t = [f32::MAX; BINS];
    let mut tri_max_t = [f32::MIN; BINS];
    let mut total = 0usize;
    for (t, tri) in mesh.indices.as_chunks::<3>().0.iter().enumerate() {
        if parts.get(t) != Some(&target_part) {
            continue;
        }
        let mut c0 = 0.0f32;
        let mut tlo = f32::MAX;
        let mut thi = f32::MIN;
        let mut n = 0usize;
        for &vi in tri {
            if let Some(v) = mesh.vertices.get(vi as usize) {
                let f = frame.to_frame(v.position)[0];
                c0 += f;
                tlo = tlo.min(f);
                thi = thi.max(f);
                n += 1;
            }
        }
        if n == 0 {
            continue;
        }
        c0 /= n as f32;
        let bin = (((c0 - b.min[0]) / span) * BINS as f32)
            .floor()
            .clamp(0.0, (BINS - 1) as f32) as usize;
        counts[bin] += 1;
        tri_min_t[bin] = tri_min_t[bin].min(tlo);
        tri_max_t[bin] = tri_max_t[bin].max(thi);
        total += 1;
    }
    if total < 24 {
        return if at_max_t { b.max[0] } else { b.min[0] };
    }
    // Walk inward from the cut end; if leading buckets hold <= ~8% of triangles and
    // lead into an empty gap before dense geometry starts, trim them.
    let sparse_limit = (total / 12).max(2);
    if !at_max_t {
        let mut seen = 0usize;
        for bin in 0..BINS / 2 {
            seen += counts[bin];
            if counts[bin] == 0 && seen > 0 && seen <= sparse_limit {
                if let Some(next_dense) = (bin + 1..BINS).find(|&k| counts[k] > sparse_limit) {
                    return tri_min_t[next_dense].min(b.max[0]);
                }
            }
        }
        b.min[0]
    } else {
        let mut seen = 0usize;
        for rev in 0..BINS / 2 {
            let bin = BINS - 1 - rev;
            seen += counts[bin];
            if counts[bin] == 0 && seen > 0 && seen <= sparse_limit {
                if let Some(next_dense) = (0..bin).rev().find(|&k| counts[k] > sparse_limit) {
                    return tri_max_t[next_dense].max(b.min[0]);
                }
            }
        }
        b.max[0]
    }
}

/// Slice box of `target_part`'s vertices near `cut_t`, plus the trimmed range
/// box from `cut_t` to the far end of `target_part`, returned as `(slice, trimmed_box)`.
fn joint_slice_box_at(
    mesh: &IrSkeletalMesh,
    frame: &WeaponFrame,
    parts: &[WeaponPart],
    b: &FrameBox,
    target_part: WeaponPart,
    cut_t: f32,
    at_max_t: bool,
) -> (FrameBox, FrameBox) {
    let span = (b.max[0] - b.min[0]).max(1e-6);
    let band = span * 0.10;
    let mut slice = FrameBox::empty();
    let mut trimmed = FrameBox::empty();
    for (t, tri) in mesh.indices.as_chunks::<3>().0.iter().enumerate() {
        if parts.get(t) != Some(&target_part) {
            continue;
        }
        for &vi in tri {
            let Some(v) = mesh.vertices.get(vi as usize) else {
                continue;
            };
            let c = frame.to_frame(v.position);
            let in_trimmed = if at_max_t {
                c[0] <= cut_t + 1e-4
            } else {
                c[0] >= cut_t - 1e-4
            };
            if in_trimmed {
                trimmed.grow(c);
            }
            let in_band = if at_max_t {
                c[0] <= cut_t + band * 0.5 && c[0] >= cut_t - band
            } else {
                c[0] >= cut_t - band * 0.5 && c[0] <= cut_t + band
            };
            if in_band {
                slice.grow(c);
            }
        }
    }
    if trimmed.is_empty() {
        trimmed = *b;
    }
    if slice.is_empty() {
        slice = trimmed;
    }
    (slice, trimmed)
}

/// Slice box of `target_part`'s vertices near its `min[0]` (`at_max_t == false`)
/// or `max[0]` (`at_max_t == true`) end along forward `t`, for flush joint matching.
pub fn joint_slice_box(
    mesh: &IrSkeletalMesh,
    frame: &WeaponFrame,
    parts: &[WeaponPart],
    boxes: &BTreeMap<WeaponPart, FrameBox>,
    target_part: WeaponPart,
    at_max_t: bool,
) -> Option<FrameBox> {
    let b = boxes.get(&target_part)?;
    let cut_t = dense_cut_t(mesh, frame, parts, b, target_part, at_max_t);
    Some(joint_slice_box_at(mesh, frame, parts, b, target_part, cut_t, at_max_t).0)
}

/// Compute `(cut_anchor, effective_joint_diameter)` in a single pass for `part`.
pub fn joint_anchor_and_diameter(
    part: WeaponPart,
    mesh: &IrSkeletalMesh,
    frame: &WeaponFrame,
    parts: &[WeaponPart],
    boxes: &BTreeMap<WeaponPart, FrameBox>,
) -> (V3, Option<f32>) {
    let fallback_anchor = || anchor(part, boxes, frame);
    let (use_part, at_max_t) = match part {
        WeaponPart::Barrel => {
            if boxes.contains_key(&WeaponPart::Barrel) {
                (WeaponPart::Barrel, false)
            } else {
                (WeaponPart::Body, true)
            }
        }
        WeaponPart::Stock => {
            if boxes.contains_key(&WeaponPart::Stock) {
                (WeaponPart::Stock, true)
            } else {
                (WeaponPart::Body, false)
            }
        }
        WeaponPart::Body => {
            let diam = boxes.get(&WeaponPart::Body).map(cross_diameter);
            return (fallback_anchor(), diam);
        }
        _ => {
            let diam = boxes
                .get(&part)
                .or_else(|| boxes.get(&WeaponPart::Body))
                .map(cross_diameter);
            return (fallback_anchor(), diam);
        }
    };
    let Some(b) = boxes.get(&use_part) else {
        return (fallback_anchor(), None);
    };
    let cut_t = dense_cut_t(mesh, frame, parts, b, use_part, at_max_t);
    let (slice, trimmed) = joint_slice_box_at(mesh, frame, parts, b, use_part, cut_t, at_max_t);
    let sc = slice.center();
    let diam = cross_diameter(&slice).max(cross_diameter(&trimmed) * 0.75);
    ([cut_t, sc[1], sc[2]], Some(diam))
}

/// Exact cross-section `(cut_anchor, diameter)` where geometric (non-bone,
/// non-accessory) weapon triangles intersect the frame plane `t == cut_t`.
pub fn cut_plane_section(
    mesh: &IrSkeletalMesh,
    frame: &WeaponFrame,
    bone_hint: &[Option<WeaponPart>],
    tri_parts: &[WeaponPart],
    cut_t: f32,
) -> Option<(V3, Option<f32>)> {
    let mut box_hs = FrameBox::empty();
    for (t, tri) in mesh.indices.as_chunks::<3>().0.iter().enumerate() {
        if bone_hint.get(t).copied().flatten().is_some() {
            continue;
        }
        if matches!(
            tri_parts.get(t).copied(),
            Some(WeaponPart::Hands | WeaponPart::Scope | WeaponPart::Grip | WeaponPart::Magazine)
        ) {
            continue;
        }
        let [Some(v0), Some(v1), Some(v2)] = [
            mesh.vertices.get(tri[0] as usize),
            mesh.vertices.get(tri[1] as usize),
            mesh.vertices.get(tri[2] as usize),
        ] else {
            continue;
        };
        let pts = [
            frame.to_frame(v0.position),
            frame.to_frame(v1.position),
            frame.to_frame(v2.position),
        ];
        for (a, b) in [(0, 1), (1, 2), (2, 0)] {
            let (pa, pb) = (pts[a], pts[b]);
            let (ta, tb) = (pa[0], pb[0]);
            if (ta <= cut_t && tb >= cut_t) || (tb <= cut_t && ta >= cut_t) {
                let dt = tb - ta;
                let u = if dt.abs() < 1e-6 {
                    0.0
                } else {
                    ((cut_t - ta) / dt).clamp(0.0, 1.0)
                };
                box_hs.grow([
                    cut_t,
                    pa[1] + (pb[1] - pa[1]) * u,
                    pa[2] + (pb[2] - pa[2]) * u,
                ]);
            }
        }
    }
    if box_hs.is_empty() {
        return None;
    }
    let c = box_hs.center();
    let d = cross_diameter(&box_hs);
    Some(([cut_t, c[1], c[2]], (d > 1e-5).then_some(d)))
}

/// Like [`anchor`], using the dense cut-end vertex slice for `Barrel` and `Stock`.
pub fn joint_anchor(
    part: WeaponPart,
    mesh: &IrSkeletalMesh,
    frame: &WeaponFrame,
    parts: &[WeaponPart],
    boxes: &BTreeMap<WeaponPart, FrameBox>,
) -> V3 {
    joint_anchor_and_diameter(part, mesh, frame, parts, boxes).0
}

/// Effective joint cross-section diameter for `part`.
pub fn joint_diameter(
    part: WeaponPart,
    mesh: &IrSkeletalMesh,
    frame: &WeaponFrame,
    parts: &[WeaponPart],
    boxes: &BTreeMap<WeaponPart, FrameBox>,
) -> Option<f32> {
    joint_anchor_and_diameter(part, mesh, frame, parts, boxes).1
}

/// The muzzle in frame coordinates: `hint` (a muzzle bone or socket) when
/// given, else the front centre of the barrel (or of the whole weapon).
pub fn muzzle(boxes: &BTreeMap<WeaponPart, FrameBox>, frame: &WeaponFrame, hint: Option<V3>) -> V3 {
    if let Some(h) = hint {
        return frame.to_frame(h);
    }
    let b = boxes
        .get(&WeaponPart::Barrel)
        .copied()
        .unwrap_or(frame.extent);
    let c = b.center();
    [b.max[0], c[1], c[2]]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::IrVertex;

    fn box_mesh(spans: &[(f32, f32, f32, f32, f32, f32)]) -> IrSkeletalMesh {
        let mut mesh = IrSkeletalMesh::new("test");
        for &(x0, x1, y0, y1, z0, z1) in spans {
            let base = mesh.vertices.len() as u32;
            for p in [[x0, y0, z0], [x1, y0, z0], [x1, y1, z1], [x0, y1, z1]] {
                mesh.add_vertex(IrVertex::new(p, [0.0, 0.0]));
            }
            mesh.indices.extend([0, 1, 2, 0, 2, 3].map(|k| base + k));
        }
        mesh
    }

    #[test]
    fn muzzle_names_match_ut3_mf_and_skip_ejectors() {
        assert!(is_muzzle_name("MF"));
        assert!(is_muzzle_name("Bio_MF"));
        assert!(is_muzzle_name("MuzzleFlashSocket"));
        assert!(is_muzzle_name("Bone_Flash02"));
        assert!(!is_muzzle_name("ShellEject"));
        assert!(!is_muzzle_name("EjectFlash"));
    }

    #[test]
    fn detects_neg_x_weapon_without_muzzle_bone_by_taper_or_rear() {
        // Tapered barrel along -X (-160..-60), fat rear drum along +X (-60..+80).
        let mesh = box_mesh(&[
            (-160.0, -60.0, -4.0, 4.0, -4.0, 4.0),
            (-60.0, 80.0, -30.0, 30.0, -30.0, 30.0),
        ]);
        let frame = detect_frame(&mesh, &[], None, None, None);
        assert_eq!(frame.forward, Axis::NegX);

        // Even with equal-area boxes, a rear hand/grip cue at +X flips forward to -X.
        let sym = box_mesh(&[(-50.0, 50.0, -10.0, 10.0, -10.0, 10.0)]);
        let frame_rear =
            detect_frame_with_rear(&sym, &[], None, None, None, Some([40.0, 0.0, 0.0]));
        assert_eq!(frame_rear.forward, Axis::NegX);
    }

    #[test]
    fn prefers_horizontal_muzzle_axis_when_z_barely_exceeds_x() {
        // Height Z=57 barely beats length X=55, but muzzle sits at +X tip (+26).
        let mesh = box_mesh(&[(-27.5, 27.5, -10.0, 10.0, -28.5, 28.5)]);
        let frame = detect_frame(&mesh, &[], None, None, Some([26.0, 0.0, 5.0]));
        assert_eq!(frame.forward, Axis::PosX);
        assert_eq!(frame.up, Axis::PosZ);
    }

    #[test]
    fn joint_anchor_uses_cut_plane_not_drooped_tip() {
        // Slanted barrel: rear slab at x=70..75 sits around z=0, tip slab at x=95..100 drops to z=-20.
        let mesh = box_mesh(&[
            (70.0, 75.0, -2.0, 2.0, -2.0, 2.0),
            (75.0, 100.0, -2.0, 2.0, -22.0, -18.0),
        ]);
        let frame = WeaponFrame {
            forward: Axis::PosX,
            up: Axis::PosZ,
            extent: FrameBox {
                min: [70.0, -22.0, -2.0],
                max: [100.0, 2.0, 2.0],
            },
        };
        let parts = vec![WeaponPart::Barrel; 4];
        let boxes = part_boxes(&mesh, &frame, &parts);
        let a = joint_anchor(WeaponPart::Barrel, &mesh, &frame, &parts, &boxes);
        // Cut slice sits at x=70, z~0 (height `a[1]`), NOT -10 from whole-part box!
        assert!((a[0] - 70.0).abs() < 1e-4);
        assert!(a[1].abs() < 1e-3, "expected cut-face z~0, got {a:?}");
    }

    #[test]
    fn sparse_outlier_tail_skipped_by_joint_anchor() {
        // 1 small outlier triangle at x=40..42, empty gap x=42..80, 22 dense barrel slabs at x=80..100.
        let mut spans = vec![(40.0, 42.0, -1.0, 1.0, -1.0, 1.0)];
        for i in 0..12 {
            let x0 = 80.0 + i as f32 * (20.0 / 12.0);
            spans.push((x0, x0 + (20.0 / 12.0), -2.0, 2.0, -2.0, 2.0));
        }
        let mesh = box_mesh(&spans);
        let frame = WeaponFrame {
            forward: Axis::PosX,
            up: Axis::PosZ,
            extent: FrameBox {
                min: [40.0, -2.0, -2.0],
                max: [100.0, 2.0, 2.0],
            },
        };
        let parts = vec![WeaponPart::Barrel; spans.len() * 2];
        let boxes = part_boxes(&mesh, &frame, &parts);
        let a = joint_anchor(WeaponPart::Barrel, &mesh, &frame, &parts, &boxes);
        assert!(
            a[0] >= 79.9,
            "expected outlier tail at x=40 skipped to dense mass >= 80, got {a:?}"
        );
    }

    #[test]
    fn stock_front_trim_and_trimmed_diameter_ignore_outlier_tail() {
        // Dense stock from x=0..25 (diameter ~4*sqrt(2)), empty gap 25..65, one tiny outlier quad at x=65..68 (huge height 20).
        let mut spans = Vec::new();
        for i in 0..14 {
            let x0 = i as f32 * (25.0 / 14.0);
            spans.push((x0, x0 + (25.0 / 14.0), -2.0, 2.0, -2.0, 2.0));
        }
        spans.push((65.0, 68.0, -10.0, 10.0, -10.0, 10.0));
        let mesh = box_mesh(&spans);
        let frame = WeaponFrame {
            forward: Axis::PosX,
            up: Axis::PosZ,
            extent: FrameBox {
                min: [0.0, -10.0, -10.0],
                max: [68.0, 10.0, 10.0],
            },
        };
        let parts = vec![WeaponPart::Stock; spans.len() * 2];
        let boxes = part_boxes(&mesh, &frame, &parts);
        let (a, d) = joint_anchor_and_diameter(WeaponPart::Stock, &mesh, &frame, &parts, &boxes);
        assert!(
            a[0] <= 25.1,
            "expected stock outlier at x=68 trimmed to <= 25.1, got {a:?}"
        );
        let diam = d.expect("stock diameter present");
        assert!(
            diam < 6.0,
            "expected trimmed diameter ~5.66 (ignoring x=68 spike), got {diam}"
        );
    }
}
