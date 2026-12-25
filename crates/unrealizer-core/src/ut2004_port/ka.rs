// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

//! Build a port's own Karma ragdoll (`KarmaData/<Pkg>.ka`) from its source
//! game's ragdoll, fitted to the port's skeleton and size.
//!
//! A `.ka` asset (MathEngine Karma XML, `ka_file_version="1.0"`) is:
//! `GEOMETRY` (shapes, bone-local, Karma units), `MODEL` (mass, inertia,
//! `geometry=`), `PART` (one per bone, `parent=`, bind `TM`), `JOINT`
//! (`part1` = child, `part2` = parent; `POS1` in the child frame, `POS2` in
//! the parent frame, axes, limits) and `NO_COLLISION` pairs. Karma units are
//! mesh units x 0.02 (`K_U2MEScale`) x the mesh's import scale; the asset's
//! `scale` attribute records that factor.
//!
//! Fitting keeps the source's shapes, masses, joint types, limits and axes
//! (bone-local data, so they carry over when the port keeps the source's bone
//! frames), scales lengths by the port's size against the source's, and
//! rebuilds every `PART` frame and joint offset from the port's own bind pose.
//! `PART` frames follow the UT3 pack's `build_ut3_karma.py` (rows = bone axes,
//! last row = position), which retail UT2004 accepts.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

/// Karma units per Unreal unit at import scale 1 (`K_U2MEScale`).
pub const ME_SCALE: f64 = 0.02;

/// One element of a `.ka` file.
#[derive(Debug, Clone, PartialEq)]
pub struct Elem {
    pub tag: String,
    pub attrs: Vec<(String, String)>,
    pub text: String,
    pub children: Vec<Elem>,
}

impl Elem {
    fn new(tag: &str, attrs: &[(&str, &str)]) -> Self {
        Elem {
            tag: tag.into(),
            attrs: attrs
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
            text: String::new(),
            children: Vec::new(),
        }
    }
    pub fn attr(&self, k: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(a, _)| a == k)
            .map(|(_, v)| v.as_str())
    }
    fn set_attr(&mut self, k: &str, v: &str) {
        match self.attrs.iter_mut().find(|(a, _)| a == k) {
            Some(a) => a.1 = v.into(),
            None => self.attrs.push((k.into(), v.into())),
        }
    }
    fn child(&self, tag: &str) -> Option<&Elem> {
        self.children.iter().find(|c| c.tag == tag)
    }
    fn child_mut(&mut self, tag: &str) -> Option<&mut Elem> {
        self.children.iter_mut().find(|c| c.tag == tag)
    }
    fn leaf(tag: &str, text: String) -> Self {
        let mut e = Elem::new(tag, &[]);
        e.text = text;
        e
    }
    fn nums(&self) -> Vec<f64> {
        self.text
            .split(',')
            .filter_map(|v| v.trim().parse().ok())
            .collect()
    }
}

/// Parse `.ka` XML (the subset Karma writes: no comments inside assets, no
/// `>` inside attribute values).
pub fn parse(text: &str) -> Vec<Elem> {
    parse_xml(text, false).unwrap_or_default()
}

// When replacing an existing pack, don't recover from truncated XML.
fn parse_xml(text: &str, strict: bool) -> Option<Vec<Elem>> {
    let mut stack: Vec<Elem> = vec![Elem::new("#root", &[])];
    let mut rest = text;
    while let Some(lt) = rest.find('<') {
        let txt = rest[..lt].trim();
        if !txt.is_empty() {
            if let Some(top) = stack.last_mut() {
                top.text.push_str(txt);
            }
        }
        rest = &rest[lt..];
        let Some(gt) = rest.find('>') else { break };
        let tag = &rest[1..gt];
        rest = &rest[gt + 1..];
        if tag.starts_with('?') || tag.starts_with('!') {
            continue;
        }
        if let Some(name) = tag.strip_prefix('/') {
            if stack.len() > 1 && stack.last().is_some_and(|e| e.tag == name.trim()) {
                let e = stack.pop().unwrap();
                stack.last_mut().unwrap().children.push(e);
            } else if strict {
                return None;
            }
            continue;
        }
        let self_closing = tag.ends_with('/');
        let tag = tag.trim_end_matches('/');
        let (name, attr_text) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
        let mut e = Elem::new(name, &[]);
        let mut a = attr_text;
        while let Some(eq) = a.find("=\"") {
            let key = a[..eq].trim().to_string();
            let after = &a[eq + 2..];
            let Some(end) = after.find('"') else { break };
            e.attrs.push((key, after[..end].to_string()));
            a = &after[end + 1..];
        }
        if strict && (!a.trim().is_empty() || stack.len() > 64) {
            return None;
        }
        if self_closing {
            stack.last_mut().unwrap().children.push(e);
        } else {
            stack.push(e);
        }
    }
    if strict && (stack.len() != 1 || !rest.trim().is_empty() || !stack[0].text.is_empty()) {
        return None;
    }
    while stack.len() > 1 {
        let e = stack.pop().unwrap();
        stack.last_mut().unwrap().children.push(e);
    }
    stack.pop().map(|r| r.children)
}

fn write_elem(out: &mut String, e: &Elem, depth: usize) {
    let ind = "\t".repeat(depth);
    let _ = write!(out, "{ind}<{}", e.tag);
    for (k, v) in &e.attrs {
        let _ = write!(out, " {k}=\"{v}\"");
    }
    if e.children.is_empty() {
        let _ = write!(out, ">{}</{}>\r\n", e.text, e.tag);
    } else {
        out.push_str(">\r\n");
        for c in &e.children {
            write_elem(out, c, depth + 1);
        }
        let _ = write!(out, "{ind}</{}>\r\n", e.tag);
    }
}

/// A `.ka` file holding `assets`.
pub fn write_file(assets: &[Elem]) -> String {
    let mut out =
        String::from("<?xml version=\"1.0\"?>\r\n\r\n<KARMA ka_file_version=\"1.0\">\r\n");
    for a in assets {
        write_elem(&mut out, a, 1);
    }
    out.push_str("</KARMA>\r\n");
    out
}

/// Replace one asset, preserving the rest of an existing Karma pack.
pub fn merge_pack(path: &std::path::Path, replacement: &Elem) -> std::io::Result<String> {
    use std::io::{Error, ErrorKind};
    let invalid = || {
        Error::new(
            ErrorKind::InvalidData,
            format!("cannot safely merge {}", path.display()),
        )
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut assets = parse_xml(text.trim_start_matches('\u{feff}'), true).ok_or_else(invalid)?;
    if assets.len() == 1 && assets[0].tag == "KARMA" {
        assets = assets.pop().unwrap().children;
    }
    if (!text.is_empty() && assets.is_empty())
        || assets
            .iter()
            .any(|a| a.tag != "ASSET" || a.attr("id").is_none_or(str::is_empty))
    {
        return Err(invalid());
    }
    let name = replacement.attr("id").ok_or_else(invalid)?;
    assets.retain(|a| !a.attr("id").unwrap().eq_ignore_ascii_case(name));
    assets.push(replacement.clone());
    Ok(write_file(&assets))
}

/// The asset `id` in a parsed `.ka`.
pub fn find_asset<'a>(file: &'a [Elem], id: &str) -> Option<&'a Elem> {
    file.iter()
        .find(|e| e.tag == "KARMA")
        .map(|k| k.children.as_slice())
        .unwrap_or(file)
        .iter()
        .find(|a| a.tag == "ASSET" && a.attr("id").is_some_and(|v| v.eq_ignore_ascii_case(id)))
}

/// A UE3 `PhysicsAsset` as a `.ka` source asset, in Karma units for the
/// mesh at import scale 1 (UE3 shapes are in Unreal units, joint positions
/// already x0.02). Masses follow shape volume and add up to 1 like UT2004's
/// own ragdolls; bodies named `cloth` touch only the world.
pub fn from_physics_asset(pa: &crate::assets::ue3::physics::PhysicsAsset) -> Elem {
    use crate::assets::ue3::physics::Shape;
    let k = ME_SCALE;
    let mut asset = Elem::new(
        "ASSET",
        &[
            ("id", &pa.name),
            ("graphic", ""),
            ("scale", "0.02"),
            ("mass_scale", "1"),
            ("length_scale", "1"),
        ],
    );
    let tm = |m: &[f32; 16]| {
        let mut v: Vec<f64> = m.iter().map(|&x| x as f64).collect();
        for x in &mut v[12..15] {
            *x *= k;
        }
        v[15] = 1.0;
        for i in [3, 7, 11] {
            v[i] = 0.0;
        }
        fmt(&v)
    };
    let pi = std::f64::consts::PI;
    let vol = |s: &Shape| match s {
        Shape::Sphere { radius, .. } => 4.0 / 3.0 * pi * (*radius as f64 * k).powi(3),
        Shape::Sphyl { radius, length, .. } => {
            let r = *radius as f64 * k;
            pi * r * r * (*length as f64 * k + 4.0 / 3.0 * r)
        }
        Shape::Box { size, .. } => size.iter().map(|&v| v as f64 * k).product(),
    };
    let total: f64 = pa
        .bodies
        .iter()
        .flat_map(|b| &b.shapes)
        .map(vol)
        .sum::<f64>()
        .max(1e-9);
    let mut bones: Vec<String> = Vec::new();
    for b in &pa.bodies {
        let id = b.bone.to_ascii_lowercase();
        let mut g = Elem::new("GEOMETRY", &[("id", &id)]);
        let (mut mass, mut com, mut inertia) = (0.0, [0.0; 3], [0.0f64; 3]);
        for (i, s) in b.shapes.iter().enumerate() {
            let pid = format!("{id}_{}", i + 1);
            let (ty, kids, m) = match s {
                Shape::Sphere { tm: m, radius } => (
                    "sphere",
                    vec![Elem::leaf("RADIUS", fmt(&[*radius as f64 * k]))],
                    m,
                ),
                Shape::Sphyl {
                    tm: m,
                    radius,
                    length,
                } => (
                    "sphyl",
                    vec![
                        Elem::leaf("RADIUS", fmt(&[*radius as f64 * k])),
                        Elem::leaf("HEIGHT", fmt(&[*length as f64 * k])),
                    ],
                    m,
                ),
                Shape::Box { tm: m, size } => (
                    "box",
                    vec![Elem::leaf("DIMS", fmt(&size.map(|v| v as f64 * k)))],
                    m,
                ),
            };
            let mut p = Elem::new("PRIMITIVE", &[("id", &pid), ("type", ty)]);
            p.children = kids;
            p.children.push(Elem::leaf("TM", tm(m)));
            g.children.push(p);
            let sm = vol(s) / total;
            let c = [m[12] as f64 * k, m[13] as f64 * k, m[14] as f64 * k];
            com = add(com, scl(c, sm));
            mass += sm;
            // Bounding-sphere inertia: rough, isotropic, never degenerate.
            let ext = match s {
                Shape::Sphere { radius, .. } => *radius as f64,
                Shape::Sphyl { radius, length, .. } => *radius as f64 + *length as f64 / 2.0,
                Shape::Box { size, .. } => len(size.map(|v| v as f64 / 2.0)),
            } * k;
            for v in &mut inertia {
                *v += 0.4 * sm * ext * ext;
            }
        }
        if mass <= 0.0 {
            continue;
        }
        com = scl(com, 1.0 / mass);
        asset.children.push(g);
        let mut model = Elem::new(
            "MODEL",
            &[
                ("id", &id),
                ("type", "dynamics_and_geometry"),
                ("geometry", &id),
            ],
        );
        let mut d = Elem::new("DYNAMICS", &[]);
        d.children = vec![
            Elem::leaf("MASS", fmt(&[mass])),
            Elem::leaf("DENSITY", "1".into()),
            Elem::leaf("MASS_OFFSET", fmt(&com)),
            Elem::leaf(
                "INERTIA",
                fmt(&[inertia[0], 0.0, 0.0, inertia[1], 0.0, inertia[2]]),
            ),
            Elem::leaf("LIN_DAMP", "0".into()),
            Elem::leaf("ANG_DAMP", "0".into()),
            Elem::leaf("FAST_SPIN", "0,1,0".into()),
            Elem::leaf("USE_FAST_SPIN", "0".into()),
        ];
        model.children.push(d);
        asset.children.push(model);
        bones.push(id);
    }
    let parent: HashMap<String, String> = pa
        .constraints
        .iter()
        .map(|c| (c.bone1.to_ascii_lowercase(), c.bone2.to_ascii_lowercase()))
        .collect();
    for id in &bones {
        let mut p = Elem::new("PART", &[("id", id), ("model", id)]);
        if let Some(par) = parent.get(id) {
            p.set_attr("parent", par);
        }
        p.children
            .push(Elem::leaf("TM", "1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1".into()));
        asset.children.push(p);
    }
    let rad = |deg: f32, limited: bool| {
        if limited {
            (deg as f64).to_radians().max(0.05)
        } else {
            2.6
        }
    };
    for c in &pa.constraints {
        let (c1, c2) = (c.bone1.to_ascii_lowercase(), c.bone2.to_ascii_lowercase());
        if !bones.contains(&c1) || !bones.contains(&c2) {
            continue;
        }
        asset
            .children
            .push(Elem::new("NO_COLLISION", &[("part1", &c1), ("part2", &c2)]));
        let v = |a: [f32; 3]| fmt(&a.map(|x| x as f64));
        let mut j = Elem::new(
            "JOINT",
            &[
                ("id", &c1),
                ("part1", &c1),
                ("part2", &c2),
                ("type", "skeletal"),
            ],
        );
        j.children = vec![
            Elem::leaf("CONE_TYPE", "2".into()),
            Elem::leaf("CONE_HALF_ANGLE_X", fmt(&[rad(c.swing1, c.swing_limited)])),
            Elem::leaf("CONE_HALF_ANGLE_Y", fmt(&[rad(c.swing2, c.swing_limited)])),
            Elem::leaf("CONE_STIFFNESS", "1000".into()),
            Elem::leaf("CONE_DAMPING", "1".into()),
            Elem::leaf("TWIST_TYPE", "2".into()),
            Elem::leaf("TWIST_HALF_ANGLE", fmt(&[rad(c.twist, c.twist_limited)])),
            Elem::leaf("TWIST_STIFFNESS", "1000".into()),
            Elem::leaf("TWIST_DAMPING", "1".into()),
            Elem::leaf("POS1", v(c.pos1)),
            Elem::leaf("POS2", v(c.pos2)),
            Elem::leaf("PRIMARY_AXIS1", v(c.pri1)),
            Elem::leaf("PRIMARY_AXIS2", v(c.pri2)),
            Elem::leaf("ORTHOGONAL_AXIS1", v(c.sec1)),
            Elem::leaf("ORTHOGONAL_AXIS2", v(c.sec2)),
        ];
        asset.children.push(j);
    }
    for (i, a) in bones.iter().enumerate() {
        if !a.contains("cloth") {
            continue;
        }
        for b in bones
            .iter()
            .take(i)
            .chain(bones.iter().skip(i + 1).filter(|b| !b.contains("cloth")))
        {
            if parent.get(a) != Some(b) && parent.get(b) != Some(a) {
                asset
                    .children
                    .push(Elem::new("NO_COLLISION", &[("part1", a), ("part2", b)]));
            }
        }
    }
    asset
}

/// A Golem skeleton bone: name, parent (-1 = root) and bind translation and
/// rotation (x, y, z, w) in the parent's Golem frame.
pub type GolemBindBone = (String, i32, [f32; 3], [f32; 4]);

/// A bone name without its skeleton prefix (`Bip01 L Thigh` -> `l thigh`).
fn bone_suffix(name: &str) -> Option<String> {
    name.split_once(' ')
        .map(|(_, s)| s.trim().to_ascii_lowercase())
}

/// Biped role of each Golem ragdoll solid from the solid tree alone (the
/// file holds no names). Every U2 ragdoll is one template: root, pelvis,
/// spine (spine1, both thighs, then any tail), spine1, spine2, neck (head,
/// both clavicles), head (its nub, then any ponytail), clavicle-upper arm-
/// forearm-hand (fingers), thigh-calf-foot-toe.
fn golem_solid_roles(parent: &[i32]) -> Vec<Option<String>> {
    let n = parent.len();
    let kids = |p: usize| -> Vec<usize> { (0..n).filter(|&c| parent[c] == p as i32).collect() };
    let mut role: Vec<Option<String>> = vec![None; n];
    let walk = |role: &mut Vec<Option<String>>, start: usize, names: &[String]| {
        let mut at = Some(start);
        for nm in names {
            let Some(i) = at else { break };
            role[i] = Some(nm.clone());
            at = kids(i).first().copied();
        }
        at
    };
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let chain = |base: &str, first: &str, n: usize| {
        (0..n)
            .map(|k| {
                if k == 0 {
                    first.to_string()
                } else {
                    format!("{base}{k}")
                }
            })
            .collect::<Vec<_>>()
    };
    let Some(root) = (0..n).find(|&i| parent[i] < 0) else {
        return role;
    };
    let Some(spine) = walk(
        &mut role,
        kids(root).first().copied().unwrap_or(root),
        &s(&["pelvis"]),
    ) else {
        return role;
    };
    let sk = kids(spine);
    let Some(neck) = walk(&mut role, spine, &s(&["spine", "spine1", "spine2"])) else {
        return role;
    };
    role[neck] = Some("neck".into());
    for (side, &t) in ["l", "r"].iter().zip(sk.iter().skip(1)) {
        let leg = [
            format!("{side} thigh"),
            format!("{side} calf"),
            format!("{side} foot"),
            format!("{side} toe0"),
        ];
        walk(&mut role, t, &leg);
    }
    if let Some(&t) = sk.get(3) {
        walk(&mut role, t, &chain("tail", "tail", 8));
    }
    let nk = kids(neck);
    if let Some(&h) = nk.first() {
        role[h] = Some("head".into());
        for &pt in kids(h).iter().skip(1).take(1) {
            walk(&mut role, pt, &chain("ponytail1", "ponytail1", 8));
        }
    }
    for (side, &c) in ["l", "r"].iter().zip(nk.iter().skip(1)) {
        let arm = [
            format!("{side} clavicle"),
            format!("{side} upperarm"),
            format!("{side} forearm"),
            format!("{side} hand"),
        ];
        walk(&mut role, c, &arm);
    }
    role
}

fn det(m: [[f64; 3]; 3]) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

// A hierarchy can use different units from its solids (8x for Aida).
// Beyond a fourfold resize, keep the solids in their original units.
const GOLEM_RESCALE_RANGE: std::ops::RangeInclusive<f64> = 0.25..=4.0;

/// How much longer the port's bones are than the Golem skeleton's the
/// ragdoll was made for (1 unless the port baked its mesh scale in).
fn golem_length_ratio(skeleton: Option<&[GolemBindBone]>, sk: &Skel) -> f64 {
    let golem: HashMap<String, f64> = skeleton
        .unwrap_or_default()
        .iter()
        .filter_map(|b| bone_suffix(&b.0).map(|s| (s, len(b.2.map(|v| v as f64)))))
        .collect();
    let mut ratios: Vec<f64> = (1..sk.names.len())
        .filter_map(|i| {
            let g = *golem.get(&bone_suffix(&sk.names[i])?)?;
            let e = len(sub(sk.world_t[i], sk.world_t[sk.parent[i]]));
            (g > 0.5 && e > 1e-3).then_some(e / g)
        })
        .collect();
    ratios.sort_by(f64::total_cmp);
    match ratios.get(ratios.len() / 2) {
        Some(&r) if GOLEM_RESCALE_RANGE.contains(&r) && (r - 1.0).abs() > 0.01 => r,
        _ => 1.0,
    }
}

/// Per port bone, the rotation (or mirror) taking Golem bone-local vectors
/// to the port's engine-space bone-local ones. With the Golem skeleton the
/// ragdoll was made for: `T_b^T M G_b`, where `G_b` / `T_b` are the bone's
/// bind frames in Golem and engine world and `M` is the signed axis
/// permutation between the two worlds that best matches the bone
/// directions; ports re-base Golem bones (which point down +Z) in their own
/// way, even bone by bone. Without one: Unrealizer's own map, (x, z, y).
fn golem_axes(skeleton: Option<&[GolemBindBone]>, sk: &Skel) -> Vec<M3> {
    let own: M3 = [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]];
    let n = sk.names.len();
    let Some(g) = skeleton else {
        return vec![own; n];
    };
    // Golem world bind frames.
    let mut gr: Vec<M3> = Vec::with_capacity(g.len());
    let mut gt: Vec<[f64; 3]> = Vec::with_capacity(g.len());
    for (i, b) in g.iter().enumerate() {
        let r = qmat(b.3.map(|v| v as f64));
        let t = b.2.map(|v| v as f64);
        match usize::try_from(b.1).ok().filter(|&p| p < i) {
            Some(p) => {
                gr.push(mm(gr[p], r));
                gt.push(add(gt[p], mv(gr[p], t)));
            }
            None => {
                gr.push(r);
                gt.push(t);
            }
        }
    }
    let gi: HashMap<String, usize> = g
        .iter()
        .enumerate()
        .filter_map(|(i, b)| bone_suffix(&b.0).map(|s| (s, i)))
        .collect();
    let matched: Vec<Option<usize>> = sk
        .names
        .iter()
        .map(|nm| bone_suffix(nm).and_then(|s| gi.get(&s).copied()))
        .collect();
    let mut dirs = Vec::new();
    for i in 1..n {
        let p = sk.parent[i];
        let (Some(a), Some(b)) = (matched[i], matched[p]) else {
            continue;
        };
        let (dg, de) = (sub(gt[a], gt[b]), sub(sk.world_t[i], sk.world_t[p]));
        if len(dg) > 0.5 && len(de) > 1e-3 {
            dirs.push((scl(dg, 1.0 / len(dg)), scl(de, 1.0 / len(de))));
        }
    }
    if dirs.len() < 3 {
        return vec![own; n];
    }
    let mut best = (f64::MIN, own);
    for perm in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        for sign in 0..8 {
            let mut m = [[0.0; 3]; 3];
            for r in 0..3 {
                m[r][perm[r]] = if sign >> r & 1 == 1 { -1.0 } else { 1.0 };
            }
            let score: f64 = dirs.iter().map(|(a, b)| dot(mv(m, *a), *b)).sum();
            if score > best.0 {
                best = (score, m);
            }
        }
    }
    let m = best.1;
    (0..n)
        .map(|i| match matched[i] {
            Some(a) => mm(tr(sk.world_r[i]), mm(m, gr[a])),
            None => own,
        })
        .collect()
}

/// An Unreal II Golem ragdoll (`GemRagdoll` in a `.gem`) as a `.ka` source
/// asset for the port skeleton `bones` (Karma units at import scale 1).
///
/// The object holds `SolidCount` 128-byte solids then `JointCount`
/// 160-byte joints. Solid `i` belongs to the `i`-th bone of the skeleton
/// whose name starts like the root's (`Merc *`, renamed `Bip01 *` by the
/// port; hand points and extra bones have none). Solid: type (0 none,
/// 1 box, 4 capsule), flags, id, position, rotation (x, y, z, w), scale,
/// mass, half sizes (capsule: x and y radii, half length along local Z).
/// Joint: type (3 = hinge), flags, id, position and rotation in the child
/// solid (hinge axis = rotated X), scale, low / high limit in degrees, two
/// unused limits, ..., child id and parent id (1-based) at words 27 / 28.
/// Golem bone-local vectors map to engine bone-local ones as (x, z, y)
/// (the port's `.psk` holds (x, -z, y), mirrored in Y); that mirror turns
/// rotation senses round, which cancels Golem's own hinge sign (its knee
/// rest bend lies outside its limits with the plain right-hand rule).
pub fn from_golem_ragdoll(
    raw: &[u8],
    skeleton: Option<&[GolemBindBone]>,
    bones: &[PskBone],
    length_ratio: Option<f64>,
) -> Result<Elem, String> {
    named_golem_ragdoll(raw, skeleton, bones, length_ratio, None)
}

pub(super) fn named_golem_ragdoll(
    raw: &[u8],
    skeleton: Option<&[GolemBindBone]>,
    bones: &[PskBone],
    length_ratio: Option<f64>,
    name: Option<&str>,
) -> Result<Elem, String> {
    use crate::assets::golem::GolemFile;
    let file = GolemFile::parse(raw).map_err(|e| e.to_string())?;
    let obj = file
        .objects
        .iter()
        .find(|o| {
            o.class_name == "GemRagdoll" && name.is_none_or(|n| o.name.eq_ignore_ascii_case(n))
        })
        .ok_or_else(|| match name {
            Some(n) => format!("no GemRagdoll object {n}"),
            None => "no GemRagdoll object".into(),
        })?;
    let d = file.data(obj);
    let solids = file.prop_u32(obj, "SolidCount").unwrap_or(0) as usize;
    let joints = file.prop_u32(obj, "JointCount").unwrap_or(0) as usize;
    if d.len() < solids * 128 + joints * 160 {
        return Err("GemRagdoll data is shorter than its solids and joints".into());
    }
    let (solid_data, rest) = d.split_at(solids * 128);
    let mut asset = golem_ragdoll_asset(
        solid_data,
        &rest[..joints * 160],
        skeleton,
        bones,
        length_ratio,
    )?;
    if name.is_some() {
        asset.set_attr("id", &obj.name);
    }
    Ok(asset)
}

fn golem_ragdoll_asset(
    d: &[u8],
    joint_data: &[u8],
    skeleton: Option<&[GolemBindBone]>,
    bones: &[PskBone],
    length_ratio: Option<f64>,
) -> Result<Elem, String> {
    let solids = d.len() / 128;
    let word = |b: &[u8], k: usize| u32::from_le_bytes(b[4 * k..4 * k + 4].try_into().unwrap());
    let flt =
        |b: &[u8], k: usize| f32::from_le_bytes(b[4 * k..4 * k + 4].try_into().unwrap()) as f64;
    let sk = Skel::checked(bones)?;
    // Skaarj solids have gaps in their IDs. Use the same lookup for
    // tree traversal and joint export.
    let by_id: HashMap<u32, usize> = d
        .as_chunks::<128>()
        .0
        .iter()
        .enumerate()
        .map(|(i, r)| (word(r, 2), i))
        .collect();
    let links = joint_data.as_chunks::<160>().0.iter().filter_map(|r| {
        let child = by_id.get(&word(r, 27))?;
        let parent = by_id.get(&word(r, 28))?;
        Some((r, *child, *parent))
    });
    let mut parent = vec![-1i32; solids];
    for (_, c, p) in links.clone() {
        parent[c] = p as i32;
    }
    let by_suffix: HashMap<String, usize> = bones
        .iter()
        .enumerate()
        .filter_map(|(i, b)| bone_suffix(&b.name).map(|s| (s, i)))
        .collect();
    let solid_bone: Vec<Option<usize>> = golem_solid_roles(&parent)
        .into_iter()
        .map(|r| r.and_then(|r| by_suffix.get(&r).copied()))
        .collect();
    if solid_bone.iter().flatten().count() < 3 {
        return Err("the ragdoll's body parts match no bones of this skeleton".into());
    }
    let maps = golem_axes(skeleton, &sk);
    let qrot = |q: [f64; 4], v: [f64; 3]| mv(qmat(q), v);
    let k = ME_SCALE
        * length_ratio
            .filter(|r| GOLEM_RESCALE_RANGE.contains(r))
            .unwrap_or_else(|| golem_length_ratio(skeleton, &sk));
    let mut asset = Elem::new(
        "ASSET",
        &[
            ("id", "GemRagdoll"),
            ("graphic", ""),
            ("scale", "0.02"),
            ("mass_scale", "1"),
            ("length_scale", "1"),
        ],
    );
    struct Solid {
        bone: usize,
        mass: f64,
    }
    let mut shaped: Vec<Solid> = Vec::new();
    for i in 0..solids {
        let r = &d[i * 128..(i + 1) * 128];
        let ty = word(r, 0);
        if ty == 0 {
            continue;
        }
        let Some(bone) = solid_bone[i] else {
            continue;
        };
        let g2e = |v: [f64; 3]| mv(maps[bone], v);
        let pos = g2e([flt(r, 3), flt(r, 4), flt(r, 5)]);
        let q = [flt(r, 6), flt(r, 7), flt(r, 8), flt(r, 9)];
        let half = [flt(r, 14), flt(r, 15), flt(r, 16)];
        let (ax, ay, az) = (
            g2e(qrot(q, [1.0, 0.0, 0.0])),
            g2e(qrot(q, [0.0, 1.0, 0.0])),
            g2e(qrot(q, [0.0, 0.0, 1.0])),
        );
        let name = bones[bone].name.to_ascii_lowercase();
        // A mirror map turns the frame left-handed: flip one axis back.
        let ay = if det(maps[bone]) < 0.0 {
            scl(ay, -1.0)
        } else {
            ay
        };
        // The (x, z, y) map is a mirror: flip one axis to stay right-handed.
        let tm = |rows: [[f64; 3]; 3]| {
            let mut v = Vec::new();
            for a in rows {
                v.extend([a[0], a[1], a[2], 0.0]);
            }
            v.extend([pos[0] * k, pos[1] * k, pos[2] * k, 1.0]);
            fmt(&v)
        };
        let (ty_name, kids, vol, ext) = match ty {
            4 => {
                let rad = (half[0] + half[1]) / 2.0 * k;
                let h = 2.0 * half[2] * k;
                (
                    "sphyl",
                    vec![
                        Elem::leaf("RADIUS", fmt(&[rad])),
                        Elem::leaf("HEIGHT", fmt(&[h])),
                        Elem::leaf("TM", tm([ax, ay, az])),
                    ],
                    std::f64::consts::PI * rad * rad * (h + 4.0 / 3.0 * rad),
                    rad + h / 2.0,
                )
            }
            _ => {
                // Box: Golem half sizes on its X, Y, Z; Karma DIMS are full.
                let dims = [2.0 * half[0] * k, 2.0 * half[1] * k, 2.0 * half[2] * k];
                (
                    "box",
                    vec![
                        Elem::leaf("DIMS", fmt(&dims)),
                        Elem::leaf("TM", tm([ax, ay, az])),
                    ],
                    dims.iter().product(),
                    len(dims.map(|v| v / 2.0)),
                )
            }
        };
        let mut g = Elem::new("GEOMETRY", &[("id", &name)]);
        let mut p = Elem::new(
            "PRIMITIVE",
            &[("id", &format!("{name}_1")), ("type", ty_name)],
        );
        p.children = kids;
        g.children.push(p);
        asset.children.push(g);
        let mass = flt(r, 13).max(1e-3);
        let _ = vol;
        let mut m = Elem::new(
            "MODEL",
            &[
                ("id", &name),
                ("type", "dynamics_and_geometry"),
                ("geometry", &name),
            ],
        );
        let mut dy = Elem::new("DYNAMICS", &[]);
        dy.children = vec![
            Elem::leaf("MASS", fmt(&[mass])),
            Elem::leaf("DENSITY", "1".into()),
            Elem::leaf("MASS_OFFSET", fmt(&scl(pos, k))),
            Elem::leaf(
                "INERTIA",
                fmt(&[
                    0.4 * mass * ext * ext,
                    0.0,
                    0.0,
                    0.4 * mass * ext * ext,
                    0.0,
                    0.4 * mass * ext * ext,
                ]),
            ),
            Elem::leaf("LIN_DAMP", "0".into()),
            Elem::leaf("ANG_DAMP", "0".into()),
            Elem::leaf("FAST_SPIN", "0,1,0".into()),
            Elem::leaf("USE_FAST_SPIN", "0".into()),
        ];
        m.children.push(dy);
        asset.children.push(m);
        shaped.push(Solid { bone, mass });
    }
    // Shapeless solids between two shaped ones (spine, spine2, clavicles)
    // stay as bodies without geometry, so every physics bone's parent bone
    // is physics too (UT2004 folds the body over at a gap).
    let under = |anc: usize, mut b: usize| {
        while b != 0 {
            b = sk.parent[b];
            if b == anc {
                return true;
            }
        }
        false
    };
    let shaped_bones: Vec<usize> = shaped.iter().map(|s| s.bone).collect();
    for i in 0..solids {
        let r = &d[i * 128..(i + 1) * 128];
        let Some(b) = solid_bone[i] else {
            continue;
        };
        if word(r, 0) != 0
            || !shaped_bones.iter().any(|&s| under(s, b))
            || !shaped_bones.iter().any(|&s| under(b, s))
        {
            continue;
        }
        let name = bones[b].name.to_ascii_lowercase();
        let mass = flt(r, 13).max(1e-3);
        let ext: f64 = 0.05;
        let mut m = Elem::new("MODEL", &[("id", &name), ("type", "dynamics_only")]);
        let mut dy = Elem::new("DYNAMICS", &[]);
        dy.children = vec![
            Elem::leaf("MASS", fmt(&[mass])),
            Elem::leaf("DENSITY", "1".into()),
            Elem::leaf("MASS_OFFSET", "0,0,0".into()),
            Elem::leaf(
                "INERTIA",
                fmt(&[
                    0.4 * mass * ext * ext,
                    0.0,
                    0.0,
                    0.4 * mass * ext * ext,
                    0.0,
                    0.4 * mass * ext * ext,
                ]),
            ),
            Elem::leaf("LIN_DAMP", "0".into()),
            Elem::leaf("ANG_DAMP", "0".into()),
            Elem::leaf("FAST_SPIN", "0,1,0".into()),
            Elem::leaf("USE_FAST_SPIN", "0".into()),
        ];
        m.children.push(dy);
        asset.children.push(m);
        shaped.push(Solid { bone: b, mass });
    }
    shaped.sort_by_key(|s| s.bone);
    // Masses relative, summing to 1 like UT2004's own ragdolls.
    let total: f64 = shaped.iter().map(|s| s.mass).sum::<f64>().max(1e-9);
    for e in asset.children.iter_mut().filter(|e| e.tag == "MODEL") {
        if let Some(dy) = e.child_mut("DYNAMICS") {
            for c in dy.children.iter_mut() {
                if c.tag == "MASS" || c.tag == "INERTIA" {
                    c.text = fmt(&c.nums().iter().map(|v| v / total).collect::<Vec<_>>());
                }
            }
        }
    }
    let is_shaped = |b: usize| shaped.iter().any(|s| s.bone == b);
    let shaped_parent = |mut b: usize| -> Option<usize> {
        while b != 0 {
            b = sk.parent[b];
            if is_shaped(b) {
                return Some(b);
            }
        }
        None
    };
    // Exclude direct neighbours in the exported tree plus the overlapping
    // torso and hip pairs in Human.ka (Female and Male). Distal limbs
    // must still make contact with the torso.
    let mut excluded = BTreeSet::new();
    for (a, b) in [
        ("pelvis", "spine1"),
        ("neck", "spine1"),
        ("l thigh", "r thigh"),
        ("l thigh", "pelvis"),
        ("r thigh", "pelvis"),
        ("l thigh", "spine"),
        ("r thigh", "spine"),
        ("l clavicle", "neck"),
        ("r clavicle", "neck"),
        ("l upperarm", "spine1"),
        ("r upperarm", "spine1"),
        ("l upperarm", "spine2"),
        ("r upperarm", "spine2"),
    ] {
        if let (Some(&a), Some(&b)) = (by_suffix.get(a), by_suffix.get(b)) {
            if is_shaped(a) && is_shaped(b) {
                excluded.insert((a.max(b), a.min(b)));
            }
        }
    }
    for s in &shaped {
        let id = bones[s.bone].name.to_ascii_lowercase();
        let mut p = Elem::new("PART", &[("id", &id), ("model", &id)]);
        if let Some(pb) = shaped_parent(s.bone) {
            p.set_attr("parent", &bones[pb].name.to_ascii_lowercase());
            excluded.insert((s.bone.max(pb), s.bone.min(pb)));
        }
        p.children
            .push(Elem::leaf("TM", "1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1".into()));
        asset.children.push(p);
    }
    for (a, b) in excluded {
        let n1 = bones[a].name.to_ascii_lowercase();
        let n2 = bones[b].name.to_ascii_lowercase();
        asset
            .children
            .push(Elem::new("NO_COLLISION", &[("part1", &n1), ("part2", &n2)]));
    }
    for (r, child, _) in links {
        let Some(cb) = solid_bone[child] else {
            continue;
        };
        let Some(pb) = is_shaped(cb).then(|| shaped_parent(cb)).flatten() else {
            continue;
        };
        let (c, pn) = (
            bones[cb].name.to_ascii_lowercase(),
            bones[pb].name.to_ascii_lowercase(),
        );
        let q = [flt(r, 6), flt(r, 7), flt(r, 8), flt(r, 9)];
        let g2e = |v: [f64; 3]| mv(maps[cb], v);
        let pos = scl(g2e([flt(r, 3), flt(r, 4), flt(r, 5)]), k);
        let axis = g2e(qrot(q, [1.0, 0.0, 0.0]));
        let orth = g2e(qrot(q, [0.0, 1.0, 0.0]));
        // Parent side from the skeleton the ragdoll was made for (the port's
        // own, at import scale 1).
        let rel = sk.rel(cb, pb);
        let pos2 = add(scl(sk.offset(cb, pb), ME_SCALE), mv(rel, pos));
        let mut je = Elem::new("JOINT", &[("id", &c), ("part1", &c), ("part2", &pn)]);
        let common = |je: &mut Elem| {
            je.children.extend([
                Elem::leaf("POS1", fmt(&pos)),
                Elem::leaf("POS2", fmt(&pos2)),
                Elem::leaf("PRIMARY_AXIS1", fmt(&axis)),
                Elem::leaf("PRIMARY_AXIS2", fmt(&mv(rel, axis))),
                Elem::leaf("ORTHOGONAL_AXIS1", fmt(&orth)),
                Elem::leaf("ORTHOGONAL_AXIS2", fmt(&mv(rel, orth))),
            ])
        };
        if word(r, 0) == 3 {
            // A mirror map reverses rotation senses, which cancels Golem's
            // own (left-handed) hinge sense; a proper rotation keeps it.
            let (lo, hi) = if det(maps[cb]) < 0.0 {
                (flt(r, 13), flt(r, 14))
            } else {
                (-flt(r, 14), -flt(r, 13))
            };
            je.set_attr("type", "hinge");
            je.children = vec![
                Elem::leaf("HIGH_LIMIT", fmt(&[hi.to_radians()])),
                Elem::leaf("LOW_LIMIT", fmt(&[lo.to_radians()])),
                Elem::leaf("HIGH_STIFFNESS", "1000".into()),
                Elem::leaf("LOW_STIFFNESS", "1000".into()),
                Elem::leaf("LIMITED", "1".into()),
                Elem::leaf("MOTORIZED", "0".into()),
                Elem::leaf("DES_VEL", "1".into()),
                Elem::leaf("MAX_FORCE", "1000".into()),
            ];
        } else {
            je.set_attr("type", "skeletal");
            je.children = vec![
                Elem::leaf("CONE_TYPE", "2".into()),
                Elem::leaf("CONE_HALF_ANGLE_X", fmt(&[0.5])),
                Elem::leaf("CONE_HALF_ANGLE_Y", fmt(&[0.5])),
                Elem::leaf("CONE_STIFFNESS", "1000".into()),
                Elem::leaf("CONE_DAMPING", "1".into()),
                Elem::leaf("TWIST_TYPE", "2".into()),
                Elem::leaf("TWIST_HALF_ANGLE", fmt(&[0.3])),
                Elem::leaf("TWIST_STIFFNESS", "1000".into()),
                Elem::leaf("TWIST_DAMPING", "1".into()),
            ];
        }
        common(&mut je);
        asset.children.push(je);
    }
    Ok(asset)
}

/// A reference-skeleton bone as stored in a `.psk` (`VJointPos`).
#[derive(Debug, Clone, PartialEq)]
pub struct PskBone {
    pub name: String,
    pub parent: usize,
    /// `Orientation` quaternion (x, y, z, w) as written.
    pub quat: [f64; 4],
    pub pos: [f64; 3],
}

/// The `REFSKELT` bones of an ActorX `.psk`.
pub fn psk_bones(bytes: &[u8]) -> Vec<PskBone> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 32 <= bytes.len() {
        let id = String::from_utf8_lossy(&bytes[i..i + 20]);
        let rd = |o: usize| i32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        let (size, count) = (rd(i + 24).max(0) as usize, rd(i + 28).max(0) as usize);
        i += 32;
        if id.starts_with("REFSKELT") {
            if size < 120 {
                break;
            }
            for k in 0..count {
                let o = i + k * size;
                if o + 120 > bytes.len() {
                    break;
                }
                let f = |p: usize| f32::from_le_bytes(bytes[p..p + 4].try_into().unwrap()) as f64;
                let name = String::from_utf8_lossy(&bytes[o..o + 64])
                    .trim_end_matches('\0')
                    .split('\0')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let parent = i32::from_le_bytes(bytes[o + 72..o + 76].try_into().unwrap());
                out.push(PskBone {
                    name,
                    parent: if k == 0 { 0 } else { parent.max(0) as usize },
                    quat: [f(o + 76), f(o + 80), f(o + 84), f(o + 88)],
                    pos: [f(o + 92), f(o + 96), f(o + 100)],
                });
            }
        }
        i += size * count;
    }
    out
}

type M3 = [[f64; 3]; 3];

fn qmat(q: [f64; 4]) -> M3 {
    let [x, y, z, w] = q;
    [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - z * w),
            2.0 * (x * z + y * w),
        ],
        [
            2.0 * (x * y + z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - x * w),
        ],
        [
            2.0 * (x * z - y * w),
            2.0 * (y * z + x * w),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ]
}
fn tr(m: M3) -> M3 {
    std::array::from_fn(|r| std::array::from_fn(|c| m[c][r]))
}
fn mm(a: M3, b: M3) -> M3 {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum()))
}
fn mv(a: M3, v: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| (0..3).map(|k| a[r][k] * v[k]).sum())
}
fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| a[i] + b[i])
}
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| a[i] - b[i])
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn scl(a: [f64; 3], s: f64) -> [f64; 3] {
    a.map(|v| v * s)
}
fn len(a: [f64; 3]) -> f64 {
    a.iter().map(|v| v * v).sum::<f64>().sqrt()
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn fmt(v: &[f64]) -> String {
    v.iter()
        .map(|x| format!("{x:.7}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// `S R S` with `S` = diag(1, -1, 1).
fn mirror_m(r: M3) -> M3 {
    std::array::from_fn(|i| {
        std::array::from_fn(|j| {
            if (i == 1) != (j == 1) {
                -r[i][j]
            } else {
                r[i][j]
            }
        })
    })
}

/// Bind frames of a psk skeleton: local rotation (`quat_to_mat(q)^T`, as the
/// UT3 pack's builder reads ActorX), world rotation and world position (UU).
struct Skel {
    names: Vec<String>,
    parent: Vec<usize>,
    local_r: Vec<M3>,
    local_t: Vec<[f64; 3]>,
    world_r: Vec<M3>,
    world_t: Vec<[f64; 3]>,
    index: HashMap<String, usize>,
}

impl Skel {
    fn checked(bones: &[PskBone]) -> Result<Self, String> {
        for (i, bone) in bones.iter().enumerate().skip(1) {
            if bone.parent >= i {
                return Err(format!(
                    "invalid PSK parent {} for bone {i} ({})",
                    bone.parent, bone.name
                ));
            }
        }
        Ok(Self::new(bones))
    }

    fn new(bones: &[PskBone]) -> Self {
        let n = bones.len();
        let mut s = Skel {
            names: bones.iter().map(|b| b.name.clone()).collect(),
            parent: bones.iter().map(|b| b.parent).collect(),
            // ActorX files are Y-mirrored against the engine (the import
            // mirrors them back); ragdolls live in engine space.
            local_r: bones.iter().map(|b| mirror_m(tr(qmat(b.quat)))).collect(),
            local_t: bones
                .iter()
                .map(|b| [b.pos[0], -b.pos[1], b.pos[2]])
                .collect(),
            world_r: vec![[[0.0; 3]; 3]; n],
            world_t: vec![[0.0; 3]; n],
            index: bones
                .iter()
                .enumerate()
                .map(|(i, b)| (b.name.to_ascii_lowercase(), i))
                .collect(),
        };
        for i in 0..n {
            if i == 0 || s.parent[i] >= i {
                s.world_r[i] = s.local_r[i];
                s.world_t[i] = s.local_t[i];
            } else {
                let p = s.parent[i];
                s.world_r[i] = mm(s.world_r[p], s.local_r[i]);
                s.world_t[i] = add(s.world_t[p], mv(s.world_r[p], s.local_t[i]));
            }
        }
        s
    }
    fn get(&self, name: &str) -> Option<usize> {
        self.index.get(&name.to_ascii_lowercase()).copied()
    }
    /// Origin of `child` in `parent`'s frame (UU).
    fn offset(&self, child: usize, parent: usize) -> [f64; 3] {
        mv(
            tr(self.world_r[parent]),
            sub(self.world_t[child], self.world_t[parent]),
        )
    }
    /// Rotation taking `child`'s frame into `parent`'s.
    fn rel(&self, child: usize, parent: usize) -> M3 {
        mm(tr(self.world_r[parent]), self.world_r[child])
    }
}

/// What to build: the source ragdoll and extra flopping chains.
#[derive(Debug, Clone, Default)]
pub struct FitRequest<'a> {
    /// Source asset (from the source game's `.ka`).
    pub source: Option<&'a Elem>,
    /// First bone of each extra chain (hair, cloth, loincloth); the chain
    /// runs down single-child descendants.
    pub chains: Vec<String>,
    /// Output asset id (the port package name).
    pub name: String,
    /// Port mesh import scale (`#exec MESH SCALE`).
    pub mesh_scale: f64,
}

/// The fitted asset and what was done.
#[derive(Debug, Clone)]
pub struct Fitted {
    pub asset: Elem,
    pub notes: Vec<String>,
    pub parts: usize,
    pub chain_parts: usize,
}

/// Fit `req.source` onto the port skeleton `bones` and add `req.chains`.
pub fn fit(bones: &[PskBone], req: &FitRequest<'_>) -> Result<Fitted, String> {
    let sk = Skel::checked(bones)?;
    let ka_per_uu = ME_SCALE * req.mesh_scale;
    let src = req.source.ok_or("no source ragdoll")?;
    let mut notes = Vec::new();
    // Every source is engine space; flag one that is not.
    if mirror_fits_better(src, &sk) {
        notes.push("ragdoll: warning: source joints match the port better mirrored in Y".into());
    }

    // Parts the port skeleton has.
    let parts_src: Vec<&Elem> = src.children.iter().filter(|c| c.tag == "PART").collect();
    let mut keep: HashSet<String> = parts_src
        .iter()
        .filter_map(|p| p.attr("id"))
        .filter(|id| sk.get(id).is_some())
        .map(str::to_ascii_lowercase)
        .collect();
    // On digitigrade skeletons (e.g. Tosc, Kai, UT2004 Aliens) whose calf ->
    // horselink -> foot chain has a non-physics HorseLink bone, omit the foot
    // just like stock UT2004 Alien.ka so Karma never logs
    // `postKarmaStep_skeletal: Bone (Bip01 L Foot) does not have physics parent (Bip01 L HorseLink)`.
    let mut horselink_children: Vec<String> = keep
        .iter()
        .filter(|id| {
            let Some(b) = sk.get(id) else {
                return false;
            };
            let p = sk.parent[b];
            p != b
                && sk.names[p].to_ascii_lowercase().contains("horselink")
                && !keep.contains(&sk.names[p].to_ascii_lowercase())
        })
        .cloned()
        .collect();
    horselink_children.sort_unstable();
    for id in &horselink_children {
        keep.remove(id);
    }
    if !horselink_children.is_empty() {
        notes.push(format!(
            "ragdoll: omitted {} below non-physics HorseLink bone (matching stock Alien.ka)",
            horselink_children.join("/")
        ));
    }
    let dropped: Vec<&str> = parts_src
        .iter()
        .filter_map(|p| p.attr("id"))
        .filter(|id| !keep.contains(&id.to_ascii_lowercase()))
        .collect();
    if !dropped.is_empty() {
        notes.push(format!(
            "ragdoll: port skeleton lacks {}; dropped",
            dropped.join("/")
        ));
    }
    if keep.is_empty() {
        return Err("no source ragdoll part matches a port bone".into());
    }

    // Compare bone origins, allowing for joints offset from the child origin.
    let mut ratios: Vec<f64> = src
        .children
        .iter()
        .filter(|j| j.tag == "JOINT")
        .filter_map(|j| {
            let (c, p) = (sk.get(j.attr("part1")?)?, sk.get(j.attr("part2")?)?);
            let pos1 = j
                .child("POS1")
                .and_then(|e| e.nums().try_into().ok())
                .unwrap_or([0.; 3]);
            let pos2 = j.child("POS2")?.nums().try_into().ok()?;
            let src_len = len(sub(pos2, mv(sk.rel(c, p), pos1)));
            let port_len = len(sk.offset(c, p)) * ka_per_uu;
            (src_len > 1e-4 && port_len > 1e-6).then_some(port_len / src_len)
        })
        .collect();
    ratios.sort_by(f64::total_cmp);
    let f = ratios.get(ratios.len() / 2).copied().unwrap_or(1.0);
    notes.push(format!(
        "ragdoll: {} fitted ({} of {} parts), size x{f:.3} of the source",
        src.attr("id").unwrap_or("?"),
        keep.len(),
        parts_src.len()
    ));

    let parent_part = |id: &str| -> Option<String> {
        parts_src
            .iter()
            .find(|p| p.attr("id").is_some_and(|v| v.eq_ignore_ascii_case(id)))
            .and_then(|p| p.attr("parent"))
            .map(str::to_ascii_lowercase)
    };
    let models_used: HashSet<String> = parts_src
        .iter()
        .filter(|p| {
            p.attr("id")
                .is_some_and(|v| keep.contains(&v.to_ascii_lowercase()))
        })
        .filter_map(|p| p.attr("model").map(str::to_ascii_lowercase))
        .collect();
    let geoms_used: HashSet<String> = src
        .children
        .iter()
        .filter(|m| m.tag == "MODEL")
        .filter(|m| {
            m.attr("id")
                .is_some_and(|v| models_used.contains(&v.to_ascii_lowercase()))
        })
        .filter_map(|m| m.attr("geometry").map(str::to_ascii_lowercase))
        .collect();

    let mut asset = Elem::new("ASSET", &[]);
    asset.attrs = src.attrs.clone();
    asset.set_attr("id", &req.name);
    asset.set_attr("graphic", &format!("{}.psk", req.name));
    asset.set_attr("scale", &format!("{ka_per_uu:.7}"));
    let lower = |e: &Elem, k: &str| e.attr(k).map(str::to_ascii_lowercase).unwrap_or_default();
    for e in &src.children {
        match e.tag.as_str() {
            "GEOMETRY" if geoms_used.contains(&lower(e, "id")) => {
                let mut g = e.clone();
                for p in g.children.iter_mut() {
                    for c in p.children.iter_mut() {
                        match c.tag.as_str() {
                            "RADIUS" | "HEIGHT" | "LENGTH" | "SIZE" | "DIMS" | "EXTENTS"
                            | "HALF_EXTENTS" => {
                                c.text = fmt(&c.nums().iter().map(|v| v * f).collect::<Vec<_>>())
                            }
                            "TM" => {
                                let mut v = c.nums();
                                if v.len() == 16 {
                                    for x in &mut v[12..15] {
                                        *x *= f;
                                    }
                                    c.text = fmt(&v);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                asset.children.push(g);
            }
            "MODEL" if models_used.contains(&lower(e, "id")) => {
                let mut m = e.clone();
                if let Some(d) = m.child_mut("DYNAMICS") {
                    for c in d.children.iter_mut() {
                        let k = match c.tag.as_str() {
                            "MASS_OFFSET" => f,
                            "INERTIA" => f * f,
                            _ => continue,
                        };
                        c.text = fmt(&c.nums().iter().map(|v| v * k).collect::<Vec<_>>());
                    }
                }
                asset.children.push(m);
            }
            _ => {}
        }
    }
    let mut worst: (f64, String) = (0.0, String::new());
    // Compute the lowest common ancestor (LCA) in `sk` of all kept bones so
    // the ragdoll always has one true anatomical root (e.g. `bip01 pelvis` on
    // standard bipeds, or `bip01` on Neban where `Bip01 Spine` and
    // `Bip01 Pelvis` are siblings under `Bip01`). If the LCA itself is not in
    // `keep`, synthesize a `dynamics_only` root part for it so every kept bone
    // connects cleanly upward with zero missing physics parents.
    let ancestors = |mut b: usize| -> Vec<usize> {
        let mut path = vec![b];
        while b != 0 && sk.parent[b] != b {
            b = sk.parent[b];
            path.push(b);
        }
        path.reverse();
        path
    };
    let mut lca_prefix: Option<Vec<usize>> = None;
    for p in &parts_src {
        let id = lower(p, "id");
        if !keep.contains(&id) {
            continue;
        }
        let Some(b) = sk.get(&id) else { continue };
        let path = ancestors(b);
        lca_prefix = Some(match lca_prefix {
            None => path,
            Some(prev) => prev
                .into_iter()
                .zip(path)
                .take_while(|(a, b)| a == b)
                .map(|(a, _)| a)
                .collect(),
        });
    }
    let lca_bone = lca_prefix.and_then(|p| p.last().copied());
    let (root_id, synthetic_root): (String, bool) = if let Some(lca) = lca_bone {
        let lca_name = sk.names[lca].to_ascii_lowercase();
        if keep.contains(&lca_name) {
            (lca_name, false)
        } else {
            keep.insert(lca_name.clone());
            let mut m = Elem::new("MODEL", &[("id", &lca_name), ("type", "dynamics_only")]);
            let mut dy = Elem::new("DYNAMICS", &[]);
            dy.children = vec![
                Elem::leaf("MASS", "0.01".into()),
                Elem::leaf("DENSITY", "1".into()),
                Elem::leaf("MASS_OFFSET", "0,0,0".into()),
                Elem::leaf("INERTIA", "0.0001,0,0,0.0001,0,0.0001".into()),
                Elem::leaf("LIN_DAMP", "0".into()),
                Elem::leaf("ANG_DAMP", "0".into()),
                Elem::leaf("FAST_SPIN", "0,1,0".into()),
                Elem::leaf("USE_FAST_SPIN", "0".into()),
            ];
            m.children.push(dy);
            asset.children.push(m);
            (lca_name, true)
        }
    } else {
        (
            parts_src
                .iter()
                .map(|p| lower(p, "id"))
                .find(|id| keep.contains(id) && parent_part(id).is_none())
                .unwrap(),
            false,
        )
    };

    // Bridge any intermediate non-physics skeleton bone (e.g. Kai's `Bip01 Neck1`
    // between `Bip01 Neck` and `Bip01 Head`) with a `dynamics_only` body so
    // Karma's `postKarmaStep_skeletal` never hits a missing physics parent.
    let mut bridge_bones: Vec<(String, String)> = Vec::new();
    let mut bridge_seen: HashSet<String> = HashSet::new();
    for p in &parts_src {
        let id = lower(p, "id");
        if !keep.contains(&id) || id == root_id {
            continue;
        }
        let Some(mut b) = sk.get(&id) else { continue };
        let mut chain: Vec<(usize, usize)> = Vec::new();
        while b != 0 && sk.parent[b] != b {
            let par = sk.parent[b];
            let pnm = sk.names[par].to_ascii_lowercase();
            if keep.contains(&pnm) {
                for &(cb, pb) in chain.iter().rev() {
                    let cnm = sk.names[cb].to_ascii_lowercase();
                    let ppnm = sk.names[pb].to_ascii_lowercase();
                    if bridge_seen.insert(cnm.clone()) {
                        bridge_bones.push((cnm, ppnm));
                    }
                }
                break;
            }
            chain.push((par, sk.parent[par]));
            b = par;
        }
    }
    for (bnm, _) in &bridge_bones {
        keep.insert(bnm.clone());
        let mut m = Elem::new("MODEL", &[("id", bnm), ("type", "dynamics_only")]);
        let mut dy = Elem::new("DYNAMICS", &[]);
        dy.children = vec![
            Elem::leaf("MASS", "0.01".into()),
            Elem::leaf("DENSITY", "1".into()),
            Elem::leaf("MASS_OFFSET", "0,0,0".into()),
            Elem::leaf("INERTIA", "0.0001,0,0,0.0001,0,0.0001".into()),
            Elem::leaf("LIN_DAMP", "0".into()),
            Elem::leaf("ANG_DAMP", "0".into()),
            Elem::leaf("FAST_SPIN", "0,1,0".into()),
            Elem::leaf("USE_FAST_SPIN", "0".into()),
        ];
        m.children.push(dy);
        asset.children.push(m);
    }

    // Resolve the nearest surviving kept ancestor for any non-root part id.
    // Prefer the direct skeleton ancestor first (guarantees zero parent gaps
    // and acyclic tree order), then the source part tree, falling back to
    // `root_id` so disconnected roots (e.g. Neban's Spine sibling of Pelvis)
    // ALWAYS connect into one single Karma partition (preventing KDynStep.cpp:584).
    let kept_ancestor = |id: &str| -> String {
        if let Some(mut b) = sk.get(id) {
            while b != 0 && sk.parent[b] != b {
                b = sk.parent[b];
                let nm = sk.names[b].to_ascii_lowercase();
                if keep.contains(&nm) && !nm.eq_ignore_ascii_case(id) {
                    return nm;
                }
            }
        }
        let mut seen = HashSet::new();
        let mut cur = parent_part(id);
        while let Some(pp) = cur {
            if !seen.insert(pp.clone()) {
                break;
            }
            if keep.contains(&pp) && !pp.eq_ignore_ascii_case(id) {
                return pp;
            }
            cur = parent_part(&pp);
        }
        root_id.clone()
    };

    // Parts: the port's bind frames.
    let mut part_ids: Vec<String> = Vec::new();
    let mut part_parent: HashMap<String, String> = HashMap::new();
    if synthetic_root {
        let mut np = Elem::new("PART", &[("id", &root_id), ("model", &root_id)]);
        np.children = vec![Elem::leaf(
            "TM",
            part_tm(&sk, sk.get(&root_id).unwrap(), ka_per_uu),
        )];
        asset.children.push(np);
        part_ids.push(root_id.clone());
    }
    for p in &parts_src {
        let id = lower(p, "id");
        if !keep.contains(&id) {
            continue;
        }
        let mut np = (*p).clone();
        np.set_attr("id", &id);
        np.set_attr("model", &lower(p, "model"));
        if id != root_id {
            let pp = kept_ancestor(&id);
            np.set_attr("parent", &pp);
            part_parent.insert(id.clone(), pp);
        } else {
            np.attrs.retain(|(k, _)| k != "parent");
        }
        np.children = vec![Elem::leaf(
            "TM",
            part_tm(&sk, sk.get(&id).unwrap(), ka_per_uu),
        )];
        asset.children.push(np);
        part_ids.push(id);
    }
    for (bnm, pp) in &bridge_bones {
        let parent = if keep.contains(pp) {
            pp.clone()
        } else {
            kept_ancestor(bnm)
        };
        let mut np = Elem::new("PART", &[("id", bnm), ("model", bnm), ("parent", &parent)]);
        np.children = vec![Elem::leaf(
            "TM",
            part_tm(&sk, sk.get(bnm).unwrap(), ka_per_uu),
        )];
        asset.children.push(np);
        part_parent.insert(bnm.clone(), parent);
        part_ids.push(bnm.clone());
    }
    let mut joined: HashSet<String> = HashSet::new();
    for e in &src.children {
        let both =
            |e: &Elem| keep.contains(&lower(e, "part1")) && keep.contains(&lower(e, "part2"));
        match e.tag.as_str() {
            "NO_COLLISION" if both(e) => asset.children.push(e.clone()),
            "JOINT" if keep.contains(&lower(e, "part1")) => {
                let p1 = lower(e, "part1");
                if p1 == root_id || joined.contains(&p1) {
                    continue;
                }
                let Some(p2) = part_parent.get(&p1).cloned() else {
                    continue;
                };
                if p2 == p1 {
                    continue;
                }
                let mut j = e.clone();
                j.set_attr("part1", &p1);
                j.set_attr("part2", &p2);
                let (c, p) = (sk.get(&p1).unwrap(), sk.get(&p2).unwrap());
                // Child-side data (POS1, axes 1) stays as authored; the
                // parent side is rebuilt from the port's bind pose so the
                // joint starts at rest.
                let rel = sk.rel(c, p);
                let v3 = |j: &Elem, t: &str| {
                    j.child(t).and_then(|x| <[f64; 3]>::try_from(x.nums()).ok())
                };
                let pos1 = scl(v3(&j, "POS1").unwrap_or([0.0; 3]), f);
                let pos2 = add(scl(sk.offset(c, p), ka_per_uu), mv(rel, pos1));
                for (a1, a2) in [
                    ("PRIMARY_AXIS1", "PRIMARY_AXIS2"),
                    ("ORTHOGONAL_AXIS1", "ORTHOGONAL_AXIS2"),
                ] {
                    let (Some(v1), old) = (v3(&j, a1), v3(&j, a2)) else {
                        continue;
                    };
                    let v2 = mv(rel, v1);
                    if let Some(o) = old {
                        let d = (o[0] * v2[0] + o[1] * v2[1] + o[2] * v2[2])
                            .clamp(-1.0, 1.0)
                            .acos();
                        if d.to_degrees() > worst.0 {
                            worst = (d.to_degrees(), format!("{} {a2}", lower(e, "id")));
                        }
                    }
                    if let Some(x) = j.child_mut(a2) {
                        x.text = fmt(&v2);
                    }
                }
                for x in j.children.iter_mut() {
                    match x.tag.as_str() {
                        "POS1" => x.text = fmt(&pos1),
                        "POS2" => x.text = fmt(&pos2),
                        _ => {}
                    }
                }
                joined.insert(p1);
                asset.children.push(j);
            }
            _ => {}
        }
    }
    // Guarantee every non-root part is connected by a joint to its kept parent
    // so Karma never splits one xPawn into multiple physics partitions
    // (KDynStep.cpp:584 `postActors.FindItemIndex(actor) == INDEX_NONE`).
    for id in &part_ids {
        let Some(pp) = part_parent.get(id) else {
            continue;
        };
        if joined.contains(id) {
            continue;
        }
        let (Some(c), Some(p)) = (sk.get(id), sk.get(pp)) else {
            continue;
        };
        let rel = sk.rel(c, p);
        let axis = [1.0, 0.0, 0.0];
        let orth = [0.0, 1.0, 0.0];
        let pos2 = scl(sk.offset(c, p), ka_per_uu);
        let mut je = Elem::new(
            "JOINT",
            &[
                ("id", id),
                ("part1", id),
                ("part2", pp),
                ("type", "skeletal"),
            ],
        );
        je.children = vec![
            Elem::leaf("CONE_TYPE", "2".into()),
            Elem::leaf("CONE_HALF_ANGLE_X", fmt(&[0.5])),
            Elem::leaf("CONE_HALF_ANGLE_Y", fmt(&[0.5])),
            Elem::leaf("CONE_STIFFNESS", "1000".into()),
            Elem::leaf("CONE_DAMPING", "1".into()),
            Elem::leaf("TWIST_TYPE", "2".into()),
            Elem::leaf("TWIST_HALF_ANGLE", fmt(&[0.3])),
            Elem::leaf("TWIST_STIFFNESS", "1000".into()),
            Elem::leaf("TWIST_DAMPING", "1".into()),
            Elem::leaf("POS1", fmt(&[0.0, 0.0, 0.0])),
            Elem::leaf("POS2", fmt(&pos2)),
            Elem::leaf("PRIMARY_AXIS1", fmt(&axis)),
            Elem::leaf("PRIMARY_AXIS2", fmt(&mv(rel, axis))),
            Elem::leaf("ORTHOGONAL_AXIS1", fmt(&orth)),
            Elem::leaf("ORTHOGONAL_AXIS2", fmt(&mv(rel, orth))),
        ];
        joined.insert(id.clone());
        asset.children.push(je);
    }

    notes.push(format!(
        "ragdoll: joint frames within {:.1} deg of the source's ({}; larger = a different skeleton)",
        worst.0, worst.1
    ));

    // Extra chains.
    let mut chain_parts = 0;
    let mut in_ragdoll: HashSet<usize> = part_ids.iter().filter_map(|id| sk.get(id)).collect();
    let mut core: Vec<usize> = in_ragdoll.iter().copied().collect();
    core.sort_unstable();
    let mut chain_bodies: Vec<usize> = Vec::new();
    // Move a requested ancestor ahead of its descendants only.
    let mut starts = Vec::new();
    for start in &req.chains {
        let at = starts
            .iter()
            .position(|s: &&String| {
                let (Some(mut b), Some(a)) = (sk.get(s), sk.get(start)) else {
                    return false;
                };
                while b > a {
                    b = sk.parent[b];
                }
                b == a
            })
            .unwrap_or(starts.len());
        starts.insert(at, start);
    }
    for start in starts {
        let Some(mut b) = sk.get(start) else {
            notes.push(format!(
                "ragdoll: chain bone {start} not on the port skeleton"
            ));
            continue;
        };
        if in_ragdoll.contains(&b) {
            continue;
        }
        let mut anc = sk.parent[b];
        while !in_ragdoll.contains(&anc) && anc != 0 {
            anc = sk.parent[anc];
        }
        if !in_ragdoll.contains(&anc) {
            notes.push(format!("ragdoll: chain {start} has no ragdoll ancestor"));
            continue;
        }
        let mut names = Vec::new();
        while !in_ragdoll.contains(&b) {
            let kids: Vec<usize> = (0..sk.names.len())
                .filter(|&k| k != b && sk.parent[k] == b)
                .collect();
            add_chain_body(
                &mut asset,
                &sk,
                b,
                anc,
                kids.first().copied(),
                ka_per_uu,
                true,
            );
            in_ragdoll.insert(b);
            chain_bodies.push(b);
            chain_parts += 1;
            names.push(sk.names[b].clone());
            if kids.len() != 1 {
                break;
            }
            anc = b;
            b = kids[0];
        }
        notes.push(format!(
            "ragdoll: added flopping chain {}",
            names.join(" > ")
        ));
    }
    // Chains only touch the world: no contacts with the body or each other.
    for (i, &a) in chain_bodies.iter().enumerate() {
        for &o in core.iter().chain(&chain_bodies[..i]) {
            let (n1, n2) = (
                sk.names[a].to_ascii_lowercase(),
                sk.names[o].to_ascii_lowercase(),
            );
            asset
                .children
                .push(Elem::new("NO_COLLISION", &[("part1", &n1), ("part2", &n2)]));
        }
    }
    let order = |t: &str| match t {
        "GEOMETRY" => 0,
        "MODEL" => 1,
        "PART" => 2,
        "NO_COLLISION" => 3,
        "JOINT" => 4,
        _ => 5,
    };
    asset.children.sort_by_key(|e| order(&e.tag));
    Ok(Fitted {
        parts: part_ids.len() + chain_parts,
        asset,
        notes,
        chain_parts,
    })
}

/// Sum of angles between each source joint offset (`POS2`) and the port's,
/// as stored and with Y mirrored; true when mirrored is closer.
fn mirror_fits_better(src: &Elem, sk: &Skel) -> bool {
    let (mut same, mut flip) = (0.0, 0.0);
    for j in src.children.iter().filter(|j| j.tag == "JOINT") {
        let (Some(c), Some(p)) = (
            j.attr("part1").and_then(|n| sk.get(n)),
            j.attr("part2").and_then(|n| sk.get(n)),
        ) else {
            continue;
        };
        let Some(Ok(a)) = j.child("POS2").map(|e| <[f64; 3]>::try_from(e.nums())) else {
            continue;
        };
        let b = sk.offset(c, p);
        let (la, lb) = (len(a), len(b));
        if la < 1e-6 || lb < 1e-6 {
            continue;
        }
        let cos = |a: [f64; 3]| (a[0] * b[0] + a[1] * b[1] + a[2] * b[2]) / (la * lb);
        same += cos(a).clamp(-1.0, 1.0).acos();
        flip += cos([a[0], -a[1], a[2]]).clamp(-1.0, 1.0).acos();
    }
    flip + 1e-3 < same
}

fn part_tm(sk: &Skel, b: usize, k: f64) -> String {
    // Rows: the bone's axes in world space (columns of its rotation).
    let r = tr(sk.world_r[b]);
    let t = scl(sk.world_t[b], k);
    let mut v = Vec::with_capacity(16);
    for axis in r {
        v.extend([axis[0], axis[1], axis[2], 0.0]);
    }
    v.extend([t[0], t[1], t[2], 1.0]);
    fmt(&v)
}

/// One capsule body on bone `b` (to its child, or along its own offset for
/// the last bone), jointed to `parent` with a loose cone.
/// A ragdoll from the skeleton alone, for a port that neither its source
/// game's ragdoll nor an installed one fits: a capsule on each main bone
/// (no nubs, ends, fingers, toes, face, attach or helper bones, none shorter
/// than 4% of the body) jointed to its nearest kept ancestor by a cone.
/// Parts touch only the world. Keeps UT2004 from closing on death.
pub fn auto_ragdoll(bones: &[PskBone], name: &str, mesh_scale: f64) -> Result<Fitted, String> {
    let n = bones.len();
    if n < 3 {
        return Err("too few bones".into());
    }
    let sk = Skel::checked(bones)?;
    let k = ME_SCALE * mesh_scale;
    let skip = |nm: &str| {
        let l = nm.to_ascii_lowercase();
        [
            "nub", "end", "dummy", "finger", "thumb", "toe", "eye", "brow", "jaw", "chin", "lip",
            "point", "weapon", "ut_", "attach", "probe", "belt", "socket", "twist", "helper",
        ]
        .iter()
        .any(|s| l.contains(s))
    };
    let (mut lo, mut hi) = ([f64::MAX; 3], [f64::MIN; 3]);
    for t in &sk.world_t {
        for i in 0..3 {
            lo[i] = lo[i].min(t[i]);
            hi[i] = hi[i].max(t[i]);
        }
    }
    let size = len(sub(hi, lo)).max(1e-3);
    // Each bone's segment: to its longest child, or (a leaf) 0.8 of its own.
    let child_of: Vec<Option<usize>> = (0..n)
        .map(|b| {
            (1..n)
                .filter(|&c| sk.parent[c] == b && c != b)
                .max_by(|&x, &y| len(sk.local_t[x]).total_cmp(&len(sk.local_t[y])))
        })
        .collect();
    let seg: Vec<f64> = (0..n)
        .map(|b| match child_of[b] {
            Some(c) => len(sk.local_t[c]),
            None => 0.8 * len(sk.local_t[b]),
        })
        .collect();
    let keep: Vec<bool> = (0..n)
        .map(|b| !skip(&sk.names[b]) && seg[b] >= 0.04 * size)
        .collect();
    let kept_parent = |mut b: usize| -> Option<usize> {
        while b != 0 {
            b = sk.parent[b];
            if keep[b] {
                return Some(b);
            }
        }
        None
    };
    let parts: Vec<usize> = (0..n).filter(|&b| keep[b]).collect();
    if parts.len() < 3 {
        return Err("fewer than 3 bones long enough for a body".into());
    }
    let root = parts[0];
    let mut asset = Elem::new(
        "ASSET",
        &[
            ("id", name),
            ("graphic", &format!("{name}.psk")),
            ("scale", &format!("{k:.7}")),
            ("mass_scale", "1"),
            ("length_scale", "1"),
        ],
    );
    let mut bridges = BTreeSet::new();
    for &b in &parts {
        if let Some(p) = kept_parent(b) {
            let mut a = sk.parent[b];
            while a != p && bridges.insert(a) {
                a = sk.parent[a];
            }
        }
    }
    for b in (0..n).filter(|b| keep[*b] || bridges.contains(b)) {
        let p = kept_parent(b).map_or(root, |_| sk.parent[b]);
        add_chain_body(
            &mut asset,
            &sk,
            b,
            if b == root { b } else { p },
            child_of[b],
            k,
            keep[b],
        );
    }
    // The first body is the root: no parent, no joint.
    let rname = sk.names[root].to_ascii_lowercase();
    asset
        .children
        .retain(|e| !(e.tag == "JOINT" && e.attr("id") == Some(rname.as_str())));
    for e in asset.children.iter_mut() {
        if e.tag == "PART" && e.attr("id") == Some(rname.as_str()) {
            e.attrs.retain(|(a, _)| a != "parent");
        }
    }
    for (i, &a) in parts.iter().enumerate() {
        for &b in &parts[..i] {
            let (n1, n2) = (
                sk.names[a].to_ascii_lowercase(),
                sk.names[b].to_ascii_lowercase(),
            );
            asset
                .children
                .push(Elem::new("NO_COLLISION", &[("part1", &n1), ("part2", &n2)]));
        }
    }
    asset.children.sort_by_key(|e| match e.tag.as_str() {
        "GEOMETRY" => 0,
        "MODEL" => 1,
        "PART" => 2,
        "NO_COLLISION" => 3,
        _ => 4,
    });
    Ok(Fitted {
        notes: vec![format!(
            "ragdoll: built from the skeleton ({} capsules, cone joints)",
            parts.len()
        )],
        parts: parts.len() + bridges.len(),
        chain_parts: 0,
        asset,
    })
}

fn add_chain_body(
    asset: &mut Elem,
    sk: &Skel,
    b: usize,
    parent: usize,
    child: Option<usize>,
    k: f64,
    collision: bool,
) {
    let name = sk.names[b].to_ascii_lowercase();
    let seg = match child {
        Some(c) => sk.local_t[c],
        None => scl(mv(tr(sk.local_r[b]), sk.local_t[b]), 0.8),
    };
    let length = len(seg);
    let l = length.max(1e-3);
    let u = if length == 0.0 {
        [0.0, 0.0, 1.0]
    } else {
        scl(seg, 1.0 / l)
    };
    let any = if u[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let a0 = {
        let c = cross(u, any);
        scl(c, 1.0 / len(c))
    };
    let a1 = cross(u, a0);
    let (lk, rk) = (l * k, (l * k * 0.22).max(0.012));
    let center = scl(seg, 0.5 * k);
    let mut tm = Vec::new();
    for a in [a0, a1, u] {
        tm.extend([a[0], a[1], a[2], 0.0]);
    }
    tm.extend([center[0], center[1], center[2], 1.0]);

    let mut g = Elem::new("GEOMETRY", &[("id", &name)]);
    let mut p = Elem::new(
        "PRIMITIVE",
        &[("id", &format!("{name}_1")), ("type", "sphyl")],
    );
    p.children = vec![
        Elem::leaf("RADIUS", fmt(&[rk])),
        Elem::leaf("HEIGHT", fmt(&[lk])),
        Elem::leaf("TM", fmt(&tm)),
    ];
    g.children.push(p);
    if collision {
        asset.children.push(g);
    }

    let mass = 0.012;
    let i = mass * (3.0 * rk * rk + lk * lk) / 12.0;
    let mut m = Elem::new(
        "MODEL",
        &[
            ("id", &name),
            ("type", "dynamics_and_geometry"),
            ("geometry", &name),
        ],
    );
    let mut d = Elem::new("DYNAMICS", &[]);
    d.children = vec![
        Elem::leaf("MASS", fmt(&[mass])),
        Elem::leaf("DENSITY", "1".into()),
        Elem::leaf("MASS_OFFSET", fmt(&center)),
        Elem::leaf("INERTIA", fmt(&[i, 0.0, 0.0, i, 0.0, i])),
        Elem::leaf("LIN_DAMP", fmt(&[0.7])),
        Elem::leaf("ANG_DAMP", fmt(&[0.35])),
        Elem::leaf("FAST_SPIN", "0,1,0".into()),
        Elem::leaf("USE_FAST_SPIN", "0".into()),
    ];
    if !collision {
        m.set_attr("type", "dynamics_only");
        m.attrs.retain(|(key, _)| key != "geometry");
    }
    m.children.push(d);
    asset.children.push(m);

    let pname = sk.names[parent].to_ascii_lowercase();
    let mut part = Elem::new(
        "PART",
        &[("id", &name), ("model", &name), ("parent", &pname)],
    );
    part.children.push(Elem::leaf("TM", part_tm(sk, b, k)));
    asset.children.push(part);

    let rel = sk.rel(b, parent);
    let mut j = Elem::new(
        "JOINT",
        &[
            ("id", &name),
            ("part1", &name),
            ("part2", &pname),
            ("type", "skeletal"),
        ],
    );
    j.children = vec![
        Elem::leaf("CONE_TYPE", "2".into()),
        Elem::leaf("CONE_HALF_ANGLE_X", fmt(&[0.7])),
        Elem::leaf("CONE_HALF_ANGLE_Y", fmt(&[0.7])),
        Elem::leaf("CONE_STIFFNESS", "1000".into()),
        Elem::leaf("CONE_DAMPING", "2".into()),
        Elem::leaf("TWIST_TYPE", "2".into()),
        Elem::leaf("TWIST_HALF_ANGLE", fmt(&[0.3])),
        Elem::leaf("TWIST_STIFFNESS", "1000".into()),
        Elem::leaf("TWIST_DAMPING", "1".into()),
        Elem::leaf("POS1", "0,0,0".into()),
        Elem::leaf("POS2", fmt(&scl(sk.offset(b, parent), k))),
        Elem::leaf("PRIMARY_AXIS1", "1,0,0".into()),
        Elem::leaf("PRIMARY_AXIS2", fmt(&[rel[0][0], rel[1][0], rel[2][0]])),
        Elem::leaf("ORTHOGONAL_AXIS1", "0,1,0".into()),
        Elem::leaf("ORTHOGONAL_AXIS2", fmt(&[rel[0][1], rel[1][1], rel[2][1]])),
    ];
    asset.children.push(j);
}

#[cfg(test)]
mod tests {
    use super::*;

    const KA: &str = r#"<?xml version="1.0"?>
<KARMA ka_file_version="1.0">
	<ASSET id="Src" graphic="a.psk" scale="0.01" mass_scale="1" length_scale="1">
		<GEOMETRY id="hips"><PRIMITIVE id="h1" type="sphere"><RADIUS>0.1</RADIUS><TM>1,0,0,0,0,1,0,0,0,0,1,0,0.05,0,0,1</TM></PRIMITIVE></GEOMETRY>
		<GEOMETRY id="leg"><PRIMITIVE id="l1" type="sphyl"><RADIUS>0.05</RADIUS><HEIGHT>0.4</HEIGHT><TM>0,0,1,0,0,1,0,0,1,0,0,0,0.2,0,0,1</TM></PRIMITIVE></GEOMETRY>
		<MODEL id="hips" type="dynamics_and_geometry" geometry="hips"><DYNAMICS><MASS>0.2</MASS><MASS_OFFSET>0.05,0,0</MASS_OFFSET><INERTIA>0.01,0,0,0.01,0,0.01</INERTIA></DYNAMICS></MODEL>
		<MODEL id="leg" type="dynamics_and_geometry" geometry="leg"><DYNAMICS><MASS>0.1</MASS><MASS_OFFSET>0.2,0,0</MASS_OFFSET><INERTIA>0.01,0,0,0.01,0,0.01</INERTIA></DYNAMICS></MODEL>
		<PART id="hips" model="hips" parent="root"><TM>1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1</TM></PART>
		<PART id="leg" model="leg" parent="hips"><TM>1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1</TM></PART>
		<NO_COLLISION part1="leg" part2="hips"></NO_COLLISION>
		<JOINT id="leg" part1="leg" part2="hips" type="hinge"><HIGH_LIMIT>1.2</HIGH_LIMIT><POS1>0,0,0</POS1><POS2>0.4,0,0</POS2><PRIMARY_AXIS1>0,0,1</PRIMARY_AXIS1></JOINT>
	</ASSET>
</KARMA>
"#;

    fn bone(name: &str, parent: usize, pos: [f64; 3]) -> PskBone {
        PskBone {
            name: name.into(),
            parent,
            quat: [0.0, 0.0, 0.0, 1.0],
            pos,
        }
    }

    #[test]
    fn pack_merge_keeps_other_assets() {
        let dir = super::super::test_dir("merge");
        let path = dir.join("Hero.ka");
        let guest = find_asset(&parse(KA), "Src").unwrap().clone();
        let hero = Elem::new("ASSET", &[("id", "Hero")]);
        let single = write_file(std::slice::from_ref(&guest));
        std::fs::write(&path, &single).unwrap();
        assert_eq!(merge_pack(&path, &guest).unwrap(), single);
        std::fs::write(
            &path,
            write_file(&[Elem::new("ASSET", &[("id", "hero")]), guest.clone()]),
        )
        .unwrap();
        let merged = parse(&merge_pack(&path, &hero).unwrap());
        assert_eq!(merged[0].children, [guest, hero]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pack_merge_accepts_unwrapped_assets_and_refuses_bad_input() {
        let dir = super::super::test_dir("unwrapped");
        let path = dir.join("Pack.ka");
        let hero = Elem::new("ASSET", &[("id", "Hero")]);
        assert_eq!(
            merge_pack(&path, &hero).unwrap(),
            write_file(std::slice::from_ref(&hero))
        );
        std::fs::write(&path, r#"<ASSET id="Keep"></ASSET>"#).unwrap();
        let merged = parse(&merge_pack(&path, &hero).unwrap());
        assert!(find_asset(&merged, "Keep").is_some() && find_asset(&merged, "Hero").is_some());
        for bad in ["not a pack", "<KARMA/>", r#"<ASSET id="Keep">"#] {
            std::fs::write(&path, bad).unwrap();
            assert!(merge_pack(&path, &hero).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pack_read_errors_are_not_empty_packs() {
        let dir = super::super::test_dir("read-error");
        assert!(merge_pack(&dir, &Elem::new("ASSET", &[("id", "Hero")])).is_err());
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn undersized_psk_records_do_not_repeat() {
        let mut raw = [0u8; 152];
        raw[..8].copy_from_slice(b"REFSKELT");
        raw[28] = 3;
        for size in [0, 119] {
            raw[24] = size;
            assert!(psk_bones(&raw).is_empty());
        }
    }

    #[test]
    fn invalid_psk_parents_fail_before_fitting() {
        let doc = parse(KA);
        let req = FitRequest {
            source: find_asset(&doc, "Src"),
            ..Default::default()
        };
        for parent in [99, 2] {
            let bones = [
                bone("Root", 0, [0.; 3]),
                bone("Leg", parent, [10.; 3]),
                bone("Hips", 1, [10.; 3]),
            ];
            assert!(fit(&bones, &req).unwrap_err().contains("parent"));
            assert!(auto_ragdoll(&bones, "Hero", 1.)
                .unwrap_err()
                .contains("parent"));
        }
    }

    #[test]
    fn joint_anchor_offset_does_not_shrink_shapes() {
        let doc = parse(
            &KA.replace("<POS1>0,", "<POS1>0.1,")
                .replace("<POS2>0.4,", "<POS2>0.5,"),
        );
        let bones = [bone("Hips", 0, [0.; 3]), bone("Leg", 0, [20., 0., 0.])];
        let req = FitRequest {
            source: find_asset(&doc, "Src"),
            mesh_scale: 1.,
            ..Default::default()
        };
        let out = fit(&bones, &req).unwrap();
        let joint = out.asset.child("JOINT").unwrap();
        assert_eq!(joint.child("POS1").unwrap().nums()[0], 0.1);
        assert_eq!(joint.child("POS2").unwrap().nums()[0], 0.5);
        assert_eq!(
            out.asset.child("GEOMETRY").unwrap().children[0]
                .child("RADIUS")
                .unwrap()
                .nums()[0],
            0.1
        );
    }

    #[test]
    fn zero_length_chain_has_finite_axes() {
        let doc = parse(KA);
        let bones = [bone("Hips", 0, [0.; 3]), bone("Tail", 0, [0.; 3])];
        let req = FitRequest {
            source: find_asset(&doc, "Src"),
            mesh_scale: 1.,
            chains: vec!["Tail".into()],
            ..Default::default()
        };
        let out = fit(&bones, &req).unwrap();
        assert_eq!(out.chain_parts, 1);
        assert!(!write_file(&[out.asset]).contains("NaN"));
    }

    #[test]
    fn overlapping_chains_follow_the_skeleton_once() {
        let doc = parse(KA);
        let bones = [
            bone("Hips", 0, [0.; 3]),
            bone("Tail1", 0, [1.; 3]),
            bone("Tail2", 1, [1.; 3]),
        ];
        for order in [["Tail1", "Tail2"], ["Tail2", "Tail1"]] {
            let req = FitRequest {
                source: find_asset(&doc, "Src"),
                mesh_scale: 1.,
                chains: order.map(String::from).to_vec(),
                ..Default::default()
            };
            let out = fit(&bones, &req).unwrap();
            assert_eq!(out.chain_parts, 2);
            let part = out
                .asset
                .children
                .iter()
                .find(|e| e.tag == "PART" && e.attr("id") == Some("tail2"))
                .unwrap();
            assert_eq!(part.attr("parent"), Some("tail1"));
            assert!(!out
                .asset
                .children
                .iter()
                .any(|e| e.tag == "NO_COLLISION" && e.attr("part1") == e.attr("part2")));
        }
    }

    #[test]
    fn automatic_ragdoll_bridges_helpers_without_collision() {
        let bones = [
            bone("Root", 0, [0.; 3]),
            bone("Spine", 0, [20.; 3]),
            bone("Helper", 1, [20.; 3]),
            bone("Head", 2, [20.; 3]),
        ];
        let out = auto_ragdoll(&bones, "Hero", 1.).unwrap();
        let item = |tag: &str, id: &str| {
            out.asset
                .children
                .iter()
                .find(|e| e.tag == tag && e.attr("id") == Some(id))
        };
        assert_eq!(item("PART", "head").unwrap().attr("parent"), Some("helper"));
        assert_eq!(
            item("JOINT", "helper").unwrap().attr("part2"),
            Some("spine")
        );
        assert_eq!(
            item("MODEL", "helper").unwrap().attr("type"),
            Some("dynamics_only")
        );
        assert!(item("GEOMETRY", "helper").is_none());
    }

    #[test]
    fn parses_and_writes_round_trip() {
        let f = parse(KA);
        let a = find_asset(&f, "src").unwrap();
        assert_eq!(a.children.iter().filter(|c| c.tag == "PART").count(), 2);
        let again = parse(&write_file(std::slice::from_ref(a)));
        assert_eq!(find_asset(&again, "Src").unwrap(), a);
    }

    #[test]
    fn fits_size_and_rebuilds_offsets_and_adds_chains() {
        let f = parse(KA);
        // Port: root, hips, leg 40 UU below hips (source POS2 0.4 at 0.01 = 40 UU),
        // mesh scale 0.5 -> Karma 0.01 per UU, same size; a two-bone tail.
        let bones = vec![
            bone("Root", 0, [0.0; 3]),
            bone("Hips", 0, [0.0, 0.0, 50.0]),
            bone("Leg", 1, [40.0, 0.0, 0.0]),
            bone("Tail1", 1, [0.0, 10.0, 0.0]),
            bone("Tail2", 3, [0.0, 10.0, 0.0]),
        ];
        let req = FitRequest {
            source: find_asset(&f, "Src"),
            chains: vec!["Tail1".into()],
            name: "PortX".into(),
            mesh_scale: 0.5,
        };
        let out = fit(&bones, &req).unwrap();
        assert_eq!(out.parts, 4);
        assert_eq!(out.chain_parts, 2);
        // The same input always writes the same file.
        for _ in 0..16 {
            let again = fit(&bones, &req).unwrap();
            assert_eq!(format!("{:?}", again.asset), format!("{:?}", out.asset));
        }
        let a = &out.asset;
        assert_eq!(a.attr("id"), Some("PortX"));
        assert_eq!(a.attr("scale"), Some("0.0100000"));
        let j = a
            .children
            .iter()
            .find(|c| c.tag == "JOINT" && c.attr("id") == Some("leg"))
            .unwrap();
        assert_eq!(j.child("POS2").unwrap().nums(), vec![0.4, 0.0, 0.0]);
        assert_eq!(j.child("HIGH_LIMIT").unwrap().text, "1.2");
        let t2 = a
            .children
            .iter()
            .find(|c| c.tag == "JOINT" && c.attr("id") == Some("tail2"))
            .unwrap();
        assert_eq!(t2.attr("part2"), Some("tail1"));
        assert!(a.children.iter().any(|c| c.tag == "NO_COLLISION"
            && c.attr("part1") == Some("tail2")
            && c.attr("part2") == Some("hips")));
        // Twice as big a port: shapes scale with it.
        let big: Vec<PskBone> = bones
            .iter()
            .map(|b| PskBone {
                pos: b.pos.map(|v| v * 2.0),
                ..b.clone()
            })
            .collect();
        let out2 = fit(&big, &req).unwrap();
        let g = out2
            .asset
            .children
            .iter()
            .find(|c| c.tag == "GEOMETRY" && c.attr("id") == Some("leg"))
            .unwrap();
        let r = g.children[0].child("RADIUS").unwrap().nums()[0];
        assert!((r - 0.1).abs() < 1e-6, "{r}");
    }

    #[test]
    fn ue3_physics_asset_becomes_a_ka_source() {
        use crate::assets::ue3::physics::{Body, Constraint, PhysicsAsset, Shape};
        let id: [f32; 16] = [
            1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 5., 0., 0., 1.,
        ];
        let body = |bone: &str| Body {
            bone: bone.into(),
            shapes: vec![Shape::Sphyl {
                tm: id,
                radius: 4.0,
                length: 10.0,
            }],
        };
        let pa = PhysicsAsset {
            name: "PA".into(),
            bodies: vec![body("b_Hips"), body("b_Leg"), body("b_cloth_1")],
            constraints: vec![Constraint {
                bone1: "b_Leg".into(),
                bone2: "b_Hips".into(),
                pos1: [0.0; 3],
                pri1: [1.0, 0.0, 0.0],
                sec1: [0.0, 1.0, 0.0],
                pos2: [0.4, 0.0, 0.0],
                pri2: [1.0, 0.0, 0.0],
                sec2: [0.0, 1.0, 0.0],
                swing_limited: true,
                twist_limited: false,
                swing1: 40.0,
                swing2: 20.0,
                twist: 10.0,
            }],
        };
        let a = from_physics_asset(&pa);
        let mass: f64 = a
            .children
            .iter()
            .filter(|c| c.tag == "MODEL")
            .map(|m| m.child("DYNAMICS").unwrap().child("MASS").unwrap().nums()[0])
            .sum();
        assert!((mass - 1.0).abs() < 1e-6);
        let g = a.children.iter().find(|c| c.tag == "GEOMETRY").unwrap();
        assert_eq!(g.children[0].child("HEIGHT").unwrap().nums(), vec![0.2]);
        let j = a.children.iter().find(|c| c.tag == "JOINT").unwrap();
        assert_eq!(j.attr("part2"), Some("b_hips"));
        let x = j.child("CONE_HALF_ANGLE_X").unwrap().nums()[0];
        assert!((x - 40f64.to_radians()).abs() < 1e-6);
        assert!(j.child("TWIST_HALF_ANGLE").unwrap().nums()[0] > 2.0);
        assert!(a.children.iter().any(|c| c.tag == "NO_COLLISION"
            && c.attr("part1") == Some("b_cloth_1")
            && c.attr("part2") == Some("b_leg")));
    }

    // A small Golem biped with box solids and joints at the bone origins.
    fn golem_biped(id_step: u32, length_ratio: Option<f64>) -> (Vec<PskBone>, Elem) {
        golem_biped_with_skeleton(id_step, length_ratio, None)
    }

    fn golem_biped_with_skeleton(
        id_step: u32,
        length_ratio: Option<f64>,
        skeleton: Option<&[GolemBindBone]>,
    ) -> (Vec<PskBone>, Elem) {
        let tree = [
            ("Root", 0),
            ("Pelvis", 0),
            ("Spine", 1),
            ("Spine1", 2),
            ("Spine2", 3),
            ("Neck", 4),
            ("Head", 5),
            ("L Clavicle", 5),
            ("L UpperArm", 7),
            ("L Forearm", 8),
            ("L Hand", 9),
            ("L Thigh", 2),
            ("L Calf", 11),
            ("R Thigh", 2),
        ];
        let id = |i: usize| 145 + i as u32 * id_step;
        let mut bones = Vec::new();
        let mut solids = Vec::new();
        let mut joints = Vec::new();
        for (i, (name, parent)) in tree.into_iter().enumerate() {
            bones.push(bone(&format!("Bip01 {name}"), parent, [10., 0., 0.]));
            let mut solid = [0u32; 32];
            solid[0] = 1;
            solid[2] = id(i);
            solid[9] = 1f32.to_bits();
            solid[13..17].copy_from_slice(&[1f32, 2., 3., 4.].map(f32::to_bits));
            solids.extend(solid.into_iter().flat_map(u32::to_le_bytes));
            if i > 0 {
                let mut joint = [0u32; 40];
                joint[9] = 1f32.to_bits();
                joint[27] = id(i);
                joint[28] = id(parent);
                joints.extend(joint.into_iter().flat_map(u32::to_le_bytes));
            }
        }
        let asset = golem_ragdoll_asset(&solids, &joints, skeleton, &bones, length_ratio).unwrap();
        (bones, asset)
    }

    fn golem_spine() -> (Vec<PskBone>, Vec<u8>, Vec<u8>) {
        let mut bones = vec![];
        let mut solids = vec![];
        let mut joints = vec![];
        for (i, name) in [
            "Bip01",
            "Bip01 Pelvis",
            "Bip01 Spine",
            "Bip01 Spine1",
            "Bip01 Spine2",
            "Bip01 Neck",
        ]
        .iter()
        .enumerate()
        {
            let mut pos = [0.; 3];
            pos[i % 3] = 10.;
            bones.push(bone(name, i.saturating_sub(1), pos));
            let mut solid = [0u32; 32];
            solid[0] = 1;
            solid[2] = i as u32;
            solid[9] = 1f32.to_bits();
            solid[13..17].fill(1f32.to_bits());
            solids.extend(solid.into_iter().flat_map(u32::to_le_bytes));
            if i > 0 {
                let mut joint = [0u32; 40];
                joint[0] = 3;
                joint[9] = 1f32.to_bits();
                joint[14] = 90f32.to_bits();
                joint[27] = i as u32;
                joint[28] = i as u32 - 1;
                joints.extend(joint.into_iter().flat_map(u32::to_le_bytes));
            }
        }
        (bones, solids, joints)
    }

    #[test]
    fn golem_uses_each_bones_handedness() {
        let (bones, solids, joints) = golem_spine();
        let bind: Vec<GolemBindBone> = bones
            .iter()
            .map(|b| {
                let [x, y, z] = b.pos.map(|v| v as f32);
                (
                    b.name.clone(),
                    b.parent as i32,
                    [x, -y, z],
                    [0., 0., 0., 1.],
                )
            })
            .collect();
        let asset = golem_ragdoll_asset(&solids, &joints, Some(&bind), &bones, None).unwrap();
        let tm = asset.child("GEOMETRY").unwrap().children[0]
            .child("TM")
            .unwrap()
            .nums();
        assert_eq!(tm[5], 1.);
        let joint = asset.child("JOINT").unwrap();
        assert_eq!(joint.child("HIGH_LIMIT").unwrap().nums()[0], 0.);
        assert!(
            (joint.child("LOW_LIMIT").unwrap().nums()[0] + std::f64::consts::FRAC_PI_2).abs()
                < 1e-5
        );
    }

    #[test]
    fn golem_selects_the_named_ragdoll() {
        let (bones, solids, joints) = golem_spine();
        // The first object has no solids. Only the second can be fitted.
        let names = b"GemRagdoll\0First\0Second\0SolidCount\0JointCount\0";
        let mut words = vec![0u32; 72];
        words[0] = u32::from_le_bytes(*b"LGEM");
        words[3..8].copy_from_slice(&[names.len() as u32, 5, 288, 2, 128]);
        words[12..14].copy_from_slice(&[2, 256]);
        words[32] = 1;
        words[48] = 2;
        words[52] = (solids.len() + joints.len()) as u32;
        words[53] = 288 + names.len() as u32;
        words[56] = 2;
        words[64..72].copy_from_slice(&[3, 6, 1, 0, 4, 5, 1, 0]);
        let mut bytes: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        bytes.extend_from_slice(names);
        bytes.extend(solids);
        bytes.extend(joints);
        let read = |name| named_golem_ragdoll(&bytes, None, &bones, None, Some(name));
        assert_eq!(read("second").unwrap().attr("id"), Some("Second"));
        assert!(read("Missing").unwrap_err().contains("Missing"));
    }

    #[test]
    fn fit_scales_all_box_dimensions() {
        let (bones, asset) = golem_biped(1, None);
        let fitted = fit(
            &bones,
            &FitRequest {
                source: Some(&asset),
                chains: vec![],
                name: "Port".into(),
                mesh_scale: 0.390625,
            },
        )
        .unwrap();
        let hand = fitted
            .asset
            .children
            .iter()
            .find(|e| e.tag == "GEOMETRY" && e.attr("id") == Some("bip01 l hand"))
            .unwrap();
        let dims = hand
            .child("PRIMITIVE")
            .unwrap()
            .child("DIMS")
            .unwrap()
            .nums();
        assert_eq!(dims, [0.03125, 0.046875, 0.0625]);
    }

    #[test]
    fn solid_ids_with_identical_low_bits_preserve_the_entire_ragdoll() {
        let (_, expected) = golem_biped(1, None);
        let (_, wide) = golem_biped(1 << 28, None);
        assert_eq!(wide, expected);
    }

    #[test]
    fn sparse_solid_ids_preserve_parts_and_joints() {
        let (_, asset) = golem_biped(17, None);
        for (child, parent) in [
            ("bip01 l forearm", "bip01 l upperarm"),
            ("bip01 l calf", "bip01 l thigh"),
        ] {
            assert!(asset.children.iter().any(|e| e.tag == "PART"
                && e.attr("id") == Some(child)
                && e.attr("parent") == Some(parent)));
            assert!(asset.children.iter().any(|e| e.tag == "JOINT"
                && e.attr("part1") == Some(child)
                && e.attr("part2") == Some(parent)));
        }
    }

    #[test]
    fn golem_limbs_collide_with_the_torso() {
        let (_, asset) = golem_biped(1, None);
        let excluded = |a: &str, b: &str| {
            asset.children.iter().any(|e| {
                let pair = (e.attr("part1"), e.attr("part2"));
                e.tag == "NO_COLLISION"
                    && (pair == (Some(a), Some(b)) || pair == (Some(b), Some(a)))
            })
        };
        assert!(excluded("bip01 l forearm", "bip01 l upperarm"));
        assert!(excluded("bip01 l clavicle", "bip01 neck"));
        assert!(excluded("bip01 l upperarm", "bip01 spine1"));
        assert!(excluded("bip01 l thigh", "bip01 r thigh"));
        for limb in ["bip01 l forearm", "bip01 l hand", "bip01 l calf"] {
            assert!(!excluded(limb, "bip01 spine1"), "{limb}");
        }
    }

    #[test]
    fn extreme_baked_scale_keeps_golem_solids_at_native_size() {
        let (_, native) = golem_biped(1, None);
        let (_, mismatched) = golem_biped(1, Some(0.125));
        assert_eq!(mismatched, native);
    }

    #[test]
    fn extreme_baked_scale_falls_back_to_measured_bone_length() {
        // The port's ten-unit spine is twice the source length.
        let source = [("Bip01 Spine".into(), -1, [5., 0., 0.], [0., 0., 0., 1.])];
        let (_, measured) = golem_biped_with_skeleton(1, Some(0.125), Some(&source));
        let dims = measured
            .child("GEOMETRY")
            .unwrap()
            .child("PRIMITIVE")
            .unwrap()
            .child("DIMS")
            .unwrap()
            .nums();
        assert_eq!(dims, [0.16, 0.24, 0.32]);
    }

    #[test]
    fn ragdoll_shapes_follow_a_resized_skeleton() {
        let golem: Vec<GolemBindBone> = ["", " Spine", " L Thigh", " L Calf"]
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let at = [0.0, 10.0 * i as f32, 0.0];
                (format!("Bip01{name}"), i as i32 - 1, at, [0., 0., 0., 1.])
            })
            .collect();
        let ratio = |k: f64| {
            let bones: Vec<PskBone> = golem
                .iter()
                .map(|b| bone(&b.0, b.1.max(0) as usize, b.2.map(|v| v as f64 * k)))
                .collect();
            golem_length_ratio(Some(&golem), &Skel::new(&bones))
        };
        assert!((ratio(1.13) - 1.13).abs() < 1e-6);
        assert_eq!(ratio(0.125), 1.0);
        assert_eq!(ratio(8.0), 1.0);
        // Rounding noise must not change a port that was not resized.
        assert_eq!(ratio(1.005), 1.0);
        assert_eq!(golem_length_ratio(None, &Skel::new(&[])), 1.0);
    }

    #[test]
    fn auto_ragdoll_skips_small_and_helper_bones() {
        let bones = vec![
            bone("Root", 0, [0.0, 0.0, 0.0]),
            bone("Spine", 0, [0.0, 0.0, 40.0]),
            bone("Head", 1, [0.0, 0.0, 40.0]),
            bone("HeadNub", 2, [0.0, 0.0, 20.0]),
            bone("LLeg", 0, [10.0, 0.0, -45.0]),
            bone("LFoot", 4, [0.0, 0.0, -45.0]),
            bone("LToe", 5, [5.0, 0.0, 0.0]),
        ];
        let f = auto_ragdoll(&bones, "T", 1.0).unwrap();
        let parts: Vec<_> = f
            .asset
            .children
            .iter()
            .filter(|e| e.tag == "PART")
            .map(|e| e.attr("id").unwrap().to_string())
            .collect();
        assert_eq!(parts, ["root", "spine", "head", "lleg"]);
        // The root body has no parent and no joint; every other one has both.
        let joints = f.asset.children.iter().filter(|e| e.tag == "JOINT").count();
        assert_eq!(joints, 3);
    }

    #[test]
    fn fit_synthesizes_lca_root_and_bridges_sibling_subtrees() {
        // Neban-style skeleton: Bip01 -> {Bip01 Spine -> {Bip01 Head, Bip01 L Clavicle -> Bip01 L UpperArm}, Bip01 Pelvis -> Bip01 L Thigh}
        let bones = vec![
            bone("Bip01", 0, [0.0, 0.0, 0.0]),
            bone("Bip01 Spine", 0, [0.0, 0.0, 10.0]),
            bone("Bip01 Head", 1, [0.0, 0.0, 20.0]),
            bone("Bip01 L Clavicle", 1, [5.0, 0.0, 15.0]),
            bone("Bip01 L UpperArm", 3, [10.0, 0.0, 0.0]),
            bone("Bip01 Pelvis", 0, [0.0, 0.0, -5.0]),
            bone("Bip01 L Thigh", 5, [5.0, 0.0, -10.0]),
        ];
        // Source ragdoll has parts for L UpperArm, Head, Pelvis, L Thigh (no Bip01/Spine/Clavicle)
        let src_xml = r#"<KARMA ka_file_version="1.0"><ASSET id="Src" graphic="" scale="0.02" mass_scale="1" length_scale="1">
            <GEOMETRY id="g"><PRIMITIVE id="g_1" type="sphere"><RADIUS>0.1</RADIUS><TM>1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1</TM></PRIMITIVE></GEOMETRY>
            <MODEL id="m" type="dynamics_and_geometry" geometry="g"><DYNAMICS><MASS>0.25</MASS><DENSITY>1</DENSITY><MASS_OFFSET>0,0,0</MASS_OFFSET><INERTIA>0.01,0,0,0.01,0,0.01</INERTIA></DYNAMICS></MODEL>
            <PART id="bip01 l upperarm" model="m"><TM>1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1</TM></PART>
            <PART id="bip01 head" model="m"><TM>1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1</TM></PART>
            <PART id="bip01 pelvis" model="m"><TM>1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1</TM></PART>
            <PART id="bip01 l thigh" model="m" parent="bip01 pelvis"><TM>1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1</TM></PART>
            <JOINT id="bip01 l thigh" part1="bip01 l thigh" part2="bip01 pelvis" type="skeletal"><POS1>0,0,0</POS1><POS2>0.1,0,-0.2</POS2><PRIMARY_AXIS1>1,0,0</PRIMARY_AXIS1><PRIMARY_AXIS2>1,0,0</PRIMARY_AXIS2><ORTHOGONAL_AXIS1>0,1,0</ORTHOGONAL_AXIS1><ORTHOGONAL_AXIS2>0,1,0</ORTHOGONAL_AXIS2></JOINT>
        </ASSET></KARMA>"#;
        let parsed = parse(src_xml);
        let src = find_asset(&parsed, "Src").unwrap();
        let out = fit(
            &bones,
            &FitRequest {
                source: Some(src),
                chains: vec![],
                name: "U2NebanTest".into(),
                mesh_scale: 1.0,
            },
        )
        .unwrap();
        let parts: HashMap<String, Option<String>> = out
            .asset
            .children
            .iter()
            .filter(|e| e.tag == "PART")
            .map(|e| {
                (
                    e.attr("id").unwrap().to_string(),
                    e.attr("parent").map(str::to_string),
                )
            })
            .collect();
        // Exactly one root (synthesized LCA `bip01`), and intermediate bones bridged.
        let roots: Vec<&String> = parts
            .iter()
            .filter(|(_, p)| p.is_none())
            .map(|(k, _)| k)
            .collect();
        assert_eq!(roots, vec!["bip01"]);
        assert_eq!(parts.get("bip01 pelvis"), Some(&Some("bip01".into())));
        assert_eq!(parts.get("bip01 spine"), Some(&Some("bip01".into())));
        assert_eq!(parts.get("bip01 head"), Some(&Some("bip01 spine".into())));
        assert_eq!(
            parts.get("bip01 l clavicle"),
            Some(&Some("bip01 spine".into()))
        );
        assert_eq!(
            parts.get("bip01 l upperarm"),
            Some(&Some("bip01 l clavicle".into()))
        );
        let joints = out
            .asset
            .children
            .iter()
            .filter(|e| e.tag == "JOINT")
            .count();
        assert_eq!(joints, parts.len() - 1);
    }

    #[test]
    fn fit_omits_foot_under_non_physics_horselink() {
        let bones = vec![
            bone("Bip01", 0, [0.0, 0.0, 0.0]),
            bone("Bip01 Pelvis", 0, [0.0, 0.0, 10.0]),
            bone("Bip01 L Calf", 1, [5.0, 0.0, -20.0]),
            bone("Bip01 L HorseLink", 2, [0.0, 0.0, -10.0]),
            bone("Bip01 L Foot", 3, [0.0, 0.0, -10.0]),
        ];
        let src_xml = r#"<KARMA ka_file_version="1.0"><ASSET id="Src" graphic="" scale="0.02" mass_scale="1" length_scale="1">
            <GEOMETRY id="g"><PRIMITIVE id="g_1" type="sphere"><RADIUS>0.1</RADIUS><TM>1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1</TM></PRIMITIVE></GEOMETRY>
            <MODEL id="m" type="dynamics_and_geometry" geometry="g"><DYNAMICS><MASS>0.33</MASS><DENSITY>1</DENSITY><MASS_OFFSET>0,0,0</MASS_OFFSET><INERTIA>0.01,0,0,0.01,0,0.01</INERTIA></DYNAMICS></MODEL>
            <PART id="bip01 pelvis" model="m"><TM>1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1</TM></PART>
            <PART id="bip01 l calf" model="m" parent="bip01 pelvis"><TM>1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1</TM></PART>
            <PART id="bip01 l foot" model="m" parent="bip01 l calf"><TM>1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1</TM></PART>
            <JOINT id="bip01 l calf" part1="bip01 l calf" part2="bip01 pelvis" type="skeletal"><POS1>0,0,0</POS1><POS2>0.1,0,-0.4</POS2><PRIMARY_AXIS1>1,0,0</PRIMARY_AXIS1><PRIMARY_AXIS2>1,0,0</PRIMARY_AXIS2><ORTHOGONAL_AXIS1>0,1,0</ORTHOGONAL_AXIS1><ORTHOGONAL_AXIS2>0,1,0</ORTHOGONAL_AXIS2></JOINT>
            <JOINT id="bip01 l foot" part1="bip01 l foot" part2="bip01 l calf" type="skeletal"><POS1>0,0,0</POS1><POS2>0,0,-0.4</POS2><PRIMARY_AXIS1>1,0,0</PRIMARY_AXIS1><PRIMARY_AXIS2>1,0,0</PRIMARY_AXIS2><ORTHOGONAL_AXIS1>0,1,0</ORTHOGONAL_AXIS1><ORTHOGONAL_AXIS2>0,1,0</ORTHOGONAL_AXIS2></JOINT>
        </ASSET></KARMA>"#;
        let parsed = parse(src_xml);
        let src = find_asset(&parsed, "Src").unwrap();
        let out = fit(
            &bones,
            &FitRequest {
                source: Some(src),
                chains: vec![],
                name: "U2ToscTest".into(),
                mesh_scale: 1.0,
            },
        )
        .unwrap();
        let part_ids: Vec<&str> = out
            .asset
            .children
            .iter()
            .filter(|e| e.tag == "PART")
            .filter_map(|e| e.attr("id"))
            .collect();
        assert!(part_ids.contains(&"bip01 pelvis"));
        assert!(part_ids.contains(&"bip01 l calf"));
        assert!(!part_ids.contains(&"bip01 l foot"));
    }
}
