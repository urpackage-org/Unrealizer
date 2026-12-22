// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

//! UE3 `PhysicsAsset`: the ragdoll bodies (`RB_BodySetup`: bone name and
//! `AggGeom` shapes in bone space, Unreal units) and joints
//! (`RB_ConstraintSetup`: the two bones, their frames and swing/twist limits).
//! Cooked packages leave out properties at their defaults; the defaults below
//! are `RB_ConstraintSetup`'s.

use super::material::{export_bytes, tagged, Tagged};
use crate::assets::common::{read_fname_text, PkgReader};
use crate::package::Package;

/// One collision shape in bone space (`TM` rows: X, Y, Z axes, origin).
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Sphere {
        tm: [f32; 16],
        radius: f32,
    },
    /// Capsule along the `TM`'s Z axis; `length` excludes the end caps.
    Sphyl {
        tm: [f32; 16],
        radius: f32,
        length: f32,
    },
    /// Full extents.
    Box {
        tm: [f32; 16],
        size: [f32; 3],
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Body {
    pub bone: String,
    pub shapes: Vec<Shape>,
}

/// `Bone1` is the child, `Bone2` the parent; each frame is in its bone's space.
#[derive(Debug, Clone, PartialEq)]
pub struct Constraint {
    pub bone1: String,
    pub bone2: String,
    pub pos1: [f32; 3],
    pub pri1: [f32; 3],
    pub sec1: [f32; 3],
    pub pos2: [f32; 3],
    pub pri2: [f32; 3],
    pub sec2: [f32; 3],
    pub swing_limited: bool,
    pub twist_limited: bool,
    /// Degrees.
    pub swing1: f32,
    pub swing2: f32,
    pub twist: f32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PhysicsAsset {
    pub name: String,
    pub bodies: Vec<Body>,
    pub constraints: Vec<Constraint>,
}

/// Every `PhysicsAsset` export in `pkg`.
pub fn read_all(pkg: &Package, data: &[u8]) -> Vec<PhysicsAsset> {
    pkg.exports
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            crate::assets::common::export_class_name(pkg, e).eq_ignore_ascii_case("PhysicsAsset")
        })
        .filter_map(|(i, e)| {
            let tags = object_tags(pkg, data, i as i32 + 1)?;
            let mut out = PhysicsAsset {
                name: e.object_name.clone(),
                ..Default::default()
            };
            for (tag, payload) in &tags {
                let refs = obj_array(pkg, payload);
                match tag.name.as_str() {
                    "BodySetup" => out
                        .bodies
                        .extend(refs.iter().filter_map(|&r| body(pkg, data, r))),
                    "ConstraintSetup" => out
                        .constraints
                        .extend(refs.iter().filter_map(|&r| constraint(pkg, data, r))),
                    _ => {}
                }
            }
            Some(out)
        })
        .collect()
}

fn object_tags<'a>(pkg: &Package, data: &'a [u8], reference: i32) -> Option<Tagged<'a>> {
    let bytes = export_bytes(pkg, data, reference)?;
    // NetIndex, then the tag list.
    tagged(pkg, bytes.get(4..)?)
}

fn i32v(pkg: &Package, b: &[u8]) -> Option<i32> {
    let raw: [u8; 4] = b.get(..4)?.try_into().ok()?;
    Some(if pkg.reverse_bytes {
        i32::from_be_bytes(raw)
    } else {
        i32::from_le_bytes(raw)
    })
}

fn f32s(pkg: &Package, b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>()
        .0
        .iter()
        .map(|&raw| {
            if pkg.reverse_bytes {
                f32::from_be_bytes(raw)
            } else {
                f32::from_le_bytes(raw)
            }
        })
        .collect()
}

fn obj_array(pkg: &Package, payload: &[u8]) -> Vec<i32> {
    let n = i32v(pkg, payload).unwrap_or(0).clamp(0, 4096) as usize;
    (0..n)
        .filter_map(|k| i32v(pkg, payload.get(4 + 4 * k..)?))
        .collect()
}

fn name(pkg: &Package, payload: &[u8]) -> Option<String> {
    let mut r = PkgReader::new(payload, pkg);
    read_fname_text(&mut r, pkg).ok()
}

fn field<'a>(tags: &Tagged<'a>, n: &str) -> Option<&'a [u8]> {
    tags.iter().find(|(t, _)| t.name == n).map(|(_, p)| *p)
}

fn vec3(pkg: &Package, tags: &Tagged<'_>, n: &str, default: [f32; 3]) -> [f32; 3] {
    field(tags, n)
        .map(|p| f32s(pkg, p))
        .and_then(|v| v.get(..3).map(|s| [s[0], s[1], s[2]]))
        .unwrap_or(default)
}

fn float(pkg: &Package, tags: &Tagged<'_>, n: &str, default: f32) -> f32 {
    field(tags, n)
        .and_then(|p| f32s(pkg, p).first().copied())
        .unwrap_or(default)
}

fn flag(tags: &Tagged<'_>, n: &str) -> bool {
    tags.iter().any(|(t, _)| t.name == n && t.bool_value)
}

fn body(pkg: &Package, data: &[u8], reference: i32) -> Option<Body> {
    let tags = object_tags(pkg, data, reference)?;
    let bone = name(pkg, field(&tags, "BoneName")?)?;
    let mut shapes = Vec::new();
    if let Some(agg) = field(&tags, "AggGeom") {
        for (tag, payload) in tagged(pkg, agg).unwrap_or_default() {
            for e in struct_array(pkg, payload) {
                // Each matrix row is stored W first (W, X, Y, Z).
                let tm: [f32; 16] = field(&e, "TM")
                    .map(|p| f32s(pkg, p))
                    .and_then(|v| <[f32; 16]>::try_from(v).ok())
                    .map(|v| std::array::from_fn(|i| v[i / 4 * 4 + (i % 4 + 1) % 4]))
                    .unwrap_or([
                        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0,
                        1.0,
                    ]);
                let f = |n| float(pkg, &e, n, 1.0);
                match tag.name.as_str() {
                    "SphereElems" => shapes.push(Shape::Sphere {
                        tm,
                        radius: f("Radius"),
                    }),
                    "SphylElems" => shapes.push(Shape::Sphyl {
                        tm,
                        radius: f("Radius"),
                        length: f("Length"),
                    }),
                    "BoxElems" => shapes.push(Shape::Box {
                        tm,
                        size: [f("X"), f("Y"), f("Z")],
                    }),
                    _ => {}
                }
            }
        }
    }
    Some(Body { bone, shapes })
}

fn struct_array<'a>(pkg: &Package, payload: &'a [u8]) -> Vec<Tagged<'a>> {
    let n = i32v(pkg, payload).unwrap_or(0).clamp(0, 4096);
    let mut rest = payload.get(4..).unwrap_or_default();
    let mut out = Vec::new();
    for _ in 0..n {
        let Some((tags, len)) = super::material::tagged_len(pkg, rest) else {
            break;
        };
        out.push(tags);
        rest = &rest[len.min(rest.len())..];
    }
    out
}

fn constraint(pkg: &Package, data: &[u8], reference: i32) -> Option<Constraint> {
    let t = object_tags(pkg, data, reference)?;
    let x = [1.0, 0.0, 0.0];
    let y = [0.0, 1.0, 0.0];
    Some(Constraint {
        bone1: name(pkg, field(&t, "ConstraintBone1")?)?,
        bone2: name(pkg, field(&t, "ConstraintBone2")?)?,
        pos1: vec3(pkg, &t, "Pos1", [0.0; 3]),
        pri1: vec3(pkg, &t, "PriAxis1", x),
        sec1: vec3(pkg, &t, "SecAxis1", y),
        pos2: vec3(pkg, &t, "Pos2", [0.0; 3]),
        pri2: vec3(pkg, &t, "PriAxis2", x),
        sec2: vec3(pkg, &t, "SecAxis2", y),
        swing_limited: flag(&t, "bSwingLimited"),
        twist_limited: flag(&t, "bTwistLimited"),
        swing1: float(pkg, &t, "Swing1LimitAngle", 45.0),
        swing2: float(pkg, &t, "Swing2LimitAngle", 45.0),
        twist: float(pkg, &t, "TwistLimitAngle", 45.0),
    })
}

#[cfg(test)]
mod tests {
    /// Prints the UT3 Krall physics asset when the game is installed.
    #[test]
    #[ignore]
    fn dump_ut3_krall() {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let p = std::path::Path::new(&home).join(
            ".local/share/Steam/steamapps/common/Unreal Tournament 3/UTGame/CookedPC/Characters/CH_AnimKrall.upk",
        );
        let (pkg, data) = crate::package::Package::open(&p).unwrap();
        for a in super::read_all(&pkg, &data) {
            println!(
                "{} bodies={} constraints={}",
                a.name,
                a.bodies.len(),
                a.constraints.len()
            );
            for b in &a.bodies {
                println!("B {} {:?}", b.bone, b.shapes);
            }
            for c in &a.constraints {
                println!("C {:?}", c);
            }
        }
    }
}
