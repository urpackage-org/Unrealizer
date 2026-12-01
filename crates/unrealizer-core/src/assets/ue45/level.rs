//! Cooked UE4/UE5 maps (`.umap`): where the level places its static
//! meshes. Every `StaticMeshComponent` export gives a mesh and a relative
//! transform; `AttachParent` chains are composed into world transforms.
//!
//! Instanced (`InstancedStaticMeshComponent`/foliage) instances, landscapes
//! and meshes that only Blueprint classes add are not placed yet.

use super::props::{Ctx, Prop, Props};
use crate::binary::BinaryReader;
use crate::error::Result;
use crate::ir::math::{rotate_by_axes, rotator_axes};
use crate::ir::IrActor;
use crate::package::{ObjectRef, Package};
use std::collections::HashMap;

/// One placed static mesh.
#[derive(Debug, Clone)]
pub struct Placement {
    /// Unreal-axes world transform (`rotation` in rotator units).
    pub actor: IrActor,
    /// The mesh's package path, e.g. `/Game/Env/SM_Rock`.
    pub mesh_package: String,
    /// The mesh object's name inside that package.
    pub mesh_name: String,
}

#[derive(Debug, Default)]
pub struct LevelPlacements {
    pub placements: Vec<Placement>,
    /// Components skipped, with why (unreadable properties, instanced, ...).
    pub skipped: Vec<String>,
}

#[derive(Clone, Copy)]
struct Xform {
    /// Scaled axes (rows), Unreal convention.
    axes: [[f32; 3]; 3],
    t: [f32; 3],
}

fn vec3(p: Option<&Prop>, default: [f32; 3]) -> [f32; 3] {
    match p {
        Some(Prop::Native(_, v)) if v.len() >= 3 => [v[0] as f32, v[1] as f32, v[2] as f32],
        Some(Prop::Struct(_, s)) => {
            let f = |k: &str, d: f32| s.get(k).and_then(Prop::as_f64).map_or(d, |v| v as f32);
            // Rotators come as Pitch/Yaw/Roll, vectors as X/Y/Z.
            if s.get("Pitch").is_some() {
                [f("Pitch", 0.0), f("Yaw", 0.0), f("Roll", 0.0)]
            } else {
                [f("X", default[0]), f("Y", default[1]), f("Z", default[2])]
            }
        }
        _ => default,
    }
}

const DEG_TO_ROT: f32 = 65536.0 / 360.0;

fn local(props: &Props) -> Xform {
    let t = vec3(props.get("RelativeLocation"), [0.0; 3]);
    let r = vec3(props.get("RelativeRotation"), [0.0; 3]);
    let s = vec3(props.get("RelativeScale3D"), [1.0; 3]);
    let to = |d: f32| (d * DEG_TO_ROT).round() as i32;
    let a = rotator_axes(to(r[0]), to(r[1]), to(r[2]));
    Xform {
        axes: [0, 1, 2].map(|i| a[i].map(|c| c * s[i])),
        t,
    }
}

fn compose(parent: &Xform, child: &Xform) -> Xform {
    let rot = rotate_by_axes(&parent.axes, child.t);
    Xform {
        axes: child.axes.map(|row| rotate_by_axes(&parent.axes, row)),
        t: [
            rot[0] + parent.t[0],
            rot[1] + parent.t[1],
            rot[2] + parent.t[2],
        ],
    }
}

/// Splits a transform into the actor fields (UE `FMatrix::Rotator`).
fn to_actor(x: &Xform, actor: &mut IrActor) {
    let len = |v: [f32; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let s = x.axes.map(len);
    let n = [0, 1, 2].map(|i| x.axes[i].map(|c| if s[i] > 0.0 { c / s[i] } else { 0.0 }));
    let (xa, ya, za) = (n[0], n[1], n[2]);
    let pitch = xa[2]
        .atan2((xa[0] * xa[0] + xa[1] * xa[1]).sqrt())
        .to_degrees();
    let yaw = xa[1].atan2(xa[0]).to_degrees();
    let to = |d: f32| (d * DEG_TO_ROT).round() as i32;
    let sy = rotator_axes(to(pitch), to(yaw), 0)[1];
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let roll = dot(za, sy).atan2(dot(ya, sy)).to_degrees();
    actor.location = x.t;
    actor.rotation = [to(pitch), to(yaw), to(roll)];
    actor.draw_scale = 1.0;
    actor.draw_scale3d = s;
}

/// `(package path, object name)` of an imported object.
fn import_path(pkg: &Package, index: i32) -> Option<(String, String)> {
    let ObjectRef::Import(i) = ObjectRef::from_raw(index) else {
        return None;
    };
    let imp = pkg.imports.get(i as usize)?;
    let mut outer = imp.outer;
    let mut top = None;
    for _ in 0..16 {
        match outer {
            ObjectRef::Import(o) => {
                let e = pkg.imports.get(o as usize)?;
                top = Some(e.object_name.clone());
                outer = e.outer;
            }
            _ => break,
        }
    }
    Some((top?, imp.object_name.clone()))
}

pub fn read_level(pkg: &Package, data: &[u8]) -> Result<LevelPlacements> {
    let ctx = Ctx::new(pkg)?;
    let class = |i: usize| crate::assets::common::export_class_name(pkg, &pkg.exports[i]);
    let mut cache: HashMap<usize, Option<Props>> = HashMap::new();
    let mut props_of = |i: usize| -> Option<Props> {
        cache
            .entry(i)
            .or_insert_with(|| {
                let e = &pkg.exports[i];
                let mut r = BinaryReader::new(data);
                r.seek(e.serial_offset as u64);
                ctx.read_object_props(&mut r, &class(i)).ok()
            })
            .clone()
    };
    let mut out = LevelPlacements::default();
    for i in 0..pkg.exports.len() {
        let c = class(i);
        if !c.ends_with("StaticMeshComponent") {
            continue;
        }
        let name = pkg.exports[i].object_name.clone();
        if c.contains("Instanced") {
            out.skipped
                .push(format!("{name}: instanced meshes are not placed yet"));
            continue;
        }
        let Some(props) = props_of(i) else {
            out.skipped
                .push(format!("{name}: properties could not be read"));
            continue;
        };
        let Some(mesh) = props.get("StaticMesh").and_then(Prop::as_object) else {
            continue; // no mesh set on this instance (class default)
        };
        let Some((mesh_package, mesh_name)) = import_path(pkg, mesh) else {
            out.skipped
                .push(format!("{name}: its mesh is not an imported asset"));
            continue;
        };
        let mut x = local(&props);
        let mut parent = props.get("AttachParent").and_then(Prop::as_object);
        for _ in 0..32 {
            let Some(ObjectRef::Export(p)) = parent.map(ObjectRef::from_raw) else {
                break;
            };
            let Some(pp) = props_of(p as usize) else {
                break;
            };
            x = compose(&local(&pp), &x);
            parent = pp.get("AttachParent").and_then(Prop::as_object);
        }
        // Name placements after their owning actor where there is one.
        let owner = match pkg.exports[i].outer {
            ObjectRef::Export(o) => pkg.exports[o as usize].object_name.clone(),
            _ => name.clone(),
        };
        let mut actor = IrActor::new(owner, c);
        to_actor(&x, &mut actor);
        actor.hidden = props
            .get("bHiddenInGame")
            .and_then(Prop::as_i64)
            .unwrap_or(0)
            != 0
            || props.get("bVisible").and_then(Prop::as_i64) == Some(0);
        out.placements.push(Placement {
            actor,
            mesh_package,
            mesh_name,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotator_round_trips_through_axes() {
        for (p, y, r) in [
            (10.0f32, 20.0, 30.0),
            (-45.0, 170.0, -90.0),
            (0.0, -90.0, 5.0),
        ] {
            let to = |d: f32| (d * DEG_TO_ROT).round() as i32;
            let x = Xform {
                axes: rotator_axes(to(p), to(y), to(r)).map(|row| row.map(|c| c * 2.0)),
                t: [1.0, 2.0, 3.0],
            };
            let mut a = IrActor::new("a", "c");
            to_actor(&x, &mut a);
            let back = rotator_axes(a.rotation[0], a.rotation[1], a.rotation[2]);
            for i in 0..3 {
                for j in 0..3 {
                    assert!((back[i][j] * 2.0 - x.axes[i][j]).abs() < 1e-3);
                }
            }
            assert!((a.draw_scale3d[0] - 2.0).abs() < 1e-4);
        }
    }
}
