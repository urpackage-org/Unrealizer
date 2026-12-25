// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Cooked UE4/UE5 maps (`.umap`): extracts placed `StaticMeshComponent`s,
//! `InstancedStaticMeshComponent` / `HISM` / `FoliageInstancedStaticMeshComponent`
//! instances, `SkeletalMeshComponent`s, `LandscapeComponent` heightmaps, and
//! punctual/sky light components along `AttachParent` chains.

use super::props::{skip_class_serialization_control, skip_object_guid, Ctx, Prop, Props};
use super::static_mesh::bulk_array;
use crate::binary::BinaryReader;
use crate::error::Result;
use crate::ir::math::{rotate_by_axes, rotator_axes};
use crate::ir::{
    IrActor, IrLight, IrLightKind, IrMeshSection, IrSkeletalMesh, IrTexture, IrVertex,
};
use crate::package::{ObjectRef, Package};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const MAX_INSTANCES_PER_COMPONENT: usize = 200_000;

/// One placed static or skeletal mesh.
#[derive(Debug, Clone)]
pub struct Placement {
    /// Unreal-axes world transform (`rotation` in rotator units).
    pub actor: IrActor,
    /// The mesh's package path, e.g. `/Game/Env/SM_Rock`.
    pub mesh_package: String,
    /// The mesh object's name inside that package.
    pub mesh_name: String,
}

/// Metadata for one `LandscapeComponent` tile referencing a heightmap texture.
#[derive(Debug, Clone)]
pub struct LandscapeTile {
    pub name: String,
    pub world_axes: [[f32; 3]; 3],
    pub world_origin: [f32; 3],
    pub subsection_size_quads: u32,
    pub num_subsections: u32,
    pub heightmap_scale_bias: [f32; 4],
    /// Local export index inside the `.umap` when `HeightmapTexture` is internal.
    pub heightmap_export: Option<usize>,
    /// External `(package_path, object_name)` when `HeightmapTexture` is an import.
    pub heightmap_package: Option<(String, String)>,
}

#[derive(Debug)]
pub struct LevelPlacements {
    /// Metres per Unreal unit for all world-space placements.
    pub meters_per_uu: f32,
    pub placements: Vec<Placement>,
    pub lights: Vec<IrLight>,
    pub landscapes: Vec<LandscapeTile>,
    /// Components skipped, with why (unreadable properties, missing ref, ...).
    pub skipped: Vec<String>,
}

impl Default for LevelPlacements {
    fn default() -> Self {
        Self {
            meters_per_uu: crate::ir::METERS_PER_UU_UE45,
            placements: Vec::new(),
            lights: Vec::new(),
            landscapes: Vec::new(),
            skipped: Vec::new(),
        }
    }
}

impl LevelPlacements {
    /// Merge placements, lights, landscape tiles, and skipped notes from another
    /// level/actor package (such as a World Partition `__ExternalActors__` cell).
    /// When `source` is `Some((pkg_path, ext_pkg))`, any internal landscape
    /// heightmap export is converted to an external `(pkg_path, export_name)`
    /// reference so callers can load it later without keeping `ext_pkg` alive.
    pub fn extend(&mut self, mut other: LevelPlacements, source: Option<(&str, &Package)>) {
        self.placements.extend(other.placements);
        self.lights.extend(other.lights);
        if let Some((pkg_path, ext_pkg)) = source {
            for tile in &mut other.landscapes {
                if let (Some(idx), None) = (tile.heightmap_export, &tile.heightmap_package) {
                    if let Some(exp) = ext_pkg.exports.get(idx) {
                        tile.heightmap_export = None;
                        tile.heightmap_package =
                            Some((pkg_path.to_string(), exp.object_name.clone()));
                    }
                }
            }
        }
        self.landscapes.extend(other.landscapes);
        self.skipped.extend(other.skipped);
    }
}

/// Maps a level path (`.../Content/<Rel>/<Map>.umap` or `/Game/<Rel>/<Map>`)
/// to its World Partition external actors prefix
/// (`.../Content/__ExternalActors__/<Rel>/<Map>/` or `/Game/__ExternalActors__/<Rel>/<Map>/`).
pub fn external_actor_prefix_for_map(map_path: &str) -> Option<String> {
    let clean = map_path.replace('\\', "/");
    let no_ext = clean.strip_suffix(".umap").or_else(|| {
        clean
            .rsplit_once('.')
            .filter(|(_, e)| e.eq_ignore_ascii_case("umap"))
            .map(|(s, _)| s)
    })?;
    let low = no_ext.to_ascii_lowercase();
    for marker in ["/content/", "/game/"] {
        if let Some(pos) = low.find(marker) {
            let split = pos + marker.len();
            return Some(format!(
                "{}__ExternalActors__/{}/",
                &no_ext[..split],
                &no_ext[split..]
            ));
        }
    }
    if low.starts_with("content/") {
        return Some(format!("content/__ExternalActors__/{}/", &no_ext[8..]));
    }
    if low.starts_with("game/") {
        return Some(format!("game/__ExternalActors__/{}/", &no_ext[5..]));
    }
    None
}

/// Walk `<Content>/__ExternalActors__/<Rel>/<Map>/` on disk for a loose `.umap`.
pub fn external_actor_files_on_disk(map_path: &Path) -> Vec<PathBuf> {
    let Some(content_root) = map_path.ancestors().find(|a| {
        a.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("Content"))
    }) else {
        return Vec::new();
    };
    let Ok(rel) = map_path.strip_prefix(content_root) else {
        return Vec::new();
    };
    let stem = rel.with_extension("");
    let dir = content_root.join("__ExternalActors__").join(stem);
    if !dir.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    collect_uassets(&dir, &mut out, 0);
    out.sort();
    out
}

fn collect_uassets(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 8 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_uassets(&p, out, depth + 1);
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("uasset"))
        {
            out.push(p);
        }
    }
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
            if s.get("Pitch").is_some() || s.get("Yaw").is_some() || s.get("Roll").is_some() {
                [f("Pitch", 0.0), f("Yaw", 0.0), f("Roll", 0.0)]
            } else {
                [f("X", default[0]), f("Y", default[1]), f("Z", default[2])]
            }
        }
        _ => default,
    }
}

const DEG_TO_ROT: f32 = 65536.0 / 360.0;

struct ComponentTransform {
    rotation: [[f32; 3]; 3],
    scale: [f32; 3],
    location: [f32; 3],
    absolute_location: bool,
    absolute_rotation: bool,
    absolute_scale: bool,
}

fn local(props: &Props) -> ComponentTransform {
    let t = vec3(props.get("RelativeLocation"), [0.0; 3]);
    let r = vec3(props.get("RelativeRotation"), [0.0; 3]);
    let s = vec3(props.get("RelativeScale3D"), [1.0; 3]);
    let to = |d: f32| (d * DEG_TO_ROT).round() as i32;
    let flag = |key| props.get(key).and_then(Prop::as_i64).unwrap_or(0) != 0;
    ComponentTransform {
        rotation: rotator_axes(to(r[0]), to(r[1]), to(r[2])),
        scale: s,
        location: t,
        absolute_location: flag("bAbsoluteLocation"),
        absolute_rotation: flag("bAbsoluteRotation"),
        absolute_scale: flag("bAbsoluteScale"),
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
    let mut s = x.axes.map(len);
    let mut n = [0, 1, 2].map(|i| x.axes[i].map(|c| if s[i] > 0.0 { c / s[i] } else { 0.0 }));
    if s.iter().filter(|&&v| v == 0.0).count() == 1 {
        let i = s.iter().position(|&v| v == 0.0).unwrap();
        let axes = n.map(glam::Vec3::from);
        n[i] = axes[(i + 1) % 3]
            .cross(axes[(i + 2) % 3])
            .normalize_or_zero()
            .to_array();
    }
    // A rotation must be right-handed. Carry any reflection in X scale.
    if glam::Mat3::from_cols_array_2d(&n).determinant() < 0.0 {
        s[0] = -s[0];
        n[0] = n[0].map(|c| -c);
    }
    let [xa, ya, za] = n;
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

fn export_slice_and_off(pkg: &Package, export_idx: usize, data: &[u8]) -> Option<(u64, usize)> {
    let e = pkg.exports.get(export_idx)?;
    let off = u64::try_from(e.serial_offset).ok()?;
    let end = if e.serial_size > 0 {
        off.saturating_add(e.serial_size as u64)
            .min(data.len() as u64) as usize
    } else {
        data.len()
    };
    (off <= end as u64).then_some((off, end))
}

fn compose_world_xform<F>(
    export_idx: usize,
    props: &Props,
    read_entry: &mut F,
) -> ComponentTransform
where
    F: FnMut(usize) -> Option<(Props, u64, usize)>,
{
    let mut chain = vec![local(props)];
    let mut parent = props.get("AttachParent").and_then(Prop::as_object);
    let mut visited = HashSet::from([export_idx]);
    while let Some(ObjectRef::Export(p)) = parent.map(ObjectRef::from_raw) {
        let pi = p as usize;
        if !visited.insert(pi) {
            break;
        }
        let Some((pp, _, _)) = read_entry(pi) else {
            break;
        };
        chain.push(local(&pp));
        parent = pp.get("AttachParent").and_then(Prop::as_object);
    }
    // Resolve parents first. Absolute rotation and scale are independent,
    // and neither prevents the parent from transforming a relative location.
    let mut world = chain.pop().unwrap();
    for mut child in chain.into_iter().rev() {
        if !child.absolute_location {
            let offset = [0, 1, 2].map(|i| child.location[i] * world.scale[i]);
            let rotated = rotate_by_axes(&world.rotation, offset);
            child.location = [0, 1, 2].map(|i| rotated[i] + world.location[i]);
        }
        if !child.absolute_rotation {
            let mirrored = world.scale.iter().chain(&child.scale).any(|s| *s < 0.0);
            child.rotation = [0, 1, 2].map(|i| {
                if !mirrored {
                    return rotate_by_axes(&world.rotation, child.rotation[i]);
                }
                let v = [0, 1, 2].map(|k| child.rotation[i][k] * world.scale[k]);
                let a = rotate_by_axes(&world.rotation, v);
                let len = a
                    .iter()
                    .map(|c| c * c)
                    .sum::<f32>()
                    .sqrt()
                    .max(f32::EPSILON);
                a.map(|c| c / len * world.scale[i].signum())
            });
            if mirrored {
                // Nonuniform scale can skew the axes. Keep descendants on the exported rotation.
                let [x, y, z] = child.rotation.map(glam::Vec3::from);
                if x.dot(y).abs().max(y.dot(z).abs()).max(z.dot(x).abs()) > 1e-6 {
                    if let Some(up) = x.cross(y).try_normalize() {
                        child.rotation = [x, up.cross(x), up].map(|v| v.to_array());
                    }
                }
            }
        }
        if !child.absolute_scale {
            child.scale = [0, 1, 2].map(|i| child.scale[i] * world.scale[i]);
        }
        world = child;
    }
    world
}

impl ComponentTransform {
    fn scaled(&self) -> Xform {
        Xform {
            axes: [0, 1, 2].map(|i| self.rotation[i].map(|c| c * self.scale[i])),
            t: self.location,
        }
    }
}

fn owner_name(pkg: &Package, export_idx: usize) -> String {
    let e = &pkg.exports[export_idx];
    match e.outer {
        ObjectRef::Export(o) => pkg
            .exports
            .get(o as usize)
            .map(|p| p.object_name.clone())
            .unwrap_or_else(|| e.object_name.clone()),
        _ => e.object_name.clone(),
    }
}

fn is_hidden(props: &Props) -> bool {
    props
        .get("bHiddenInGame")
        .and_then(Prop::as_i64)
        .unwrap_or(0)
        != 0
        || props.get("bVisible").and_then(Prop::as_i64) == Some(0)
}

fn matrix_to_xform_f32(m: &[f32; 16]) -> Xform {
    Xform {
        axes: [[m[0], m[1], m[2]], [m[4], m[5], m[6]], [m[8], m[9], m[10]]],
        t: [m[12], m[13], m[14]],
    }
}

fn vec4_prop(p: Option<&Prop>, default: [f32; 4]) -> [f32; 4] {
    match p {
        Some(Prop::Native(_, v)) if v.len() >= 4 => {
            [v[0] as f32, v[1] as f32, v[2] as f32, v[3] as f32]
        }
        Some(Prop::Struct(_, s)) => {
            let f = |k: &str, d: f32| s.get(k).and_then(Prop::as_f64).map_or(d, |v| v as f32);
            [
                f("X", default[0]),
                f("Y", default[1]),
                f("Z", default[2]),
                f("W", default[3]),
            ]
        }
        _ => default,
    }
}

fn extract_prop_instances(props: &Props) -> Vec<Xform> {
    let Some(arr) = props.get("PerInstanceSMData").map(Prop::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(s) = entry.as_struct() else {
            continue;
        };
        let Some(tr) = s.get("Transform") else {
            continue;
        };
        match tr {
            Prop::Native(_, v) if v.len() >= 16 => {
                let mut m = [0.0f32; 16];
                for (i, dst) in m.iter_mut().enumerate() {
                    *dst = v[i] as f32;
                }
                out.push(matrix_to_xform_f32(&m));
            }
            Prop::Struct(_, ms) => {
                let x = vec4_prop(ms.get("XPlane"), [1.0, 0.0, 0.0, 0.0]);
                let y = vec4_prop(ms.get("YPlane"), [0.0, 1.0, 0.0, 0.0]);
                let z = vec4_prop(ms.get("ZPlane"), [0.0, 0.0, 1.0, 0.0]);
                let w = vec4_prop(ms.get("WPlane"), [0.0, 0.0, 0.0, 1.0]);
                out.push(Xform {
                    axes: [[x[0], x[1], x[2]], [y[0], y[1], y[2]], [z[0], z[1], z[2]]],
                    t: [w[0], w[1], w[2]],
                });
            }
            _ => {}
        }
    }
    out
}

fn is_valid_instance_elem_size(elem: usize) -> bool {
    matches!(elem, 64 | 72 | 80 | 128)
}

fn extract_binary_instances(
    tail: &[u8],
    name: &str,
    skipped: &mut Vec<String>,
) -> Result<Vec<Xform>> {
    if tail.len() < 8 {
        return Ok(Vec::new());
    }
    let mut r = BinaryReader::new(tail);
    if skip_object_guid(&mut r).is_err() || r.remaining() < 8 {
        return Ok(Vec::new());
    }
    // Cooked ISM (4.22+ / SerializeInstancedStaticMeshRenderData) may precede PerInstanceSMData
    // with `i32 bCooked`. Detect it safely by checking the following element size.
    if r.remaining() >= 12 {
        let pos = r.position();
        let first = r.read_i32()?;
        let second = r.read_i32()?;
        if (first == 0 || first == 1) && second >= 0 && is_valid_instance_elem_size(second as usize)
        {
            r.seek(pos + 4);
        } else {
            r.seek(pos);
        }
    }
    let pos = r.position();
    let peek_elem = r.read_i32()?;
    if peek_elem <= 0 || !is_valid_instance_elem_size(peek_elem as usize) {
        return Ok(Vec::new());
    }
    r.seek(pos);

    let (elem, n, bytes) = match bulk_array(&mut r) {
        Ok(v) => v,
        Err(_) => return Ok(Vec::new()),
    };
    if n == 0 || !is_valid_instance_elem_size(elem) {
        return Ok(Vec::new());
    }
    if n > MAX_INSTANCES_PER_COMPONENT {
        skipped.push(format!(
            "{name}: omitted {} of {n} instances",
            n - MAX_INSTANCES_PER_COMPONENT
        ));
    }
    let n = n.min(MAX_INSTANCES_PER_COMPONENT);
    let mut out = Vec::with_capacity(n);
    let mut br = BinaryReader::new(bytes);
    if elem == 128 {
        for _ in 0..n {
            let mut m = [0.0f32; 16];
            for dst in &mut m {
                *dst = br.read_f64()? as f32;
            }
            out.push(matrix_to_xform_f32(&m));
        }
    } else {
        let extra = elem - 64;
        for _ in 0..n {
            let mut m = [0.0f32; 16];
            for dst in &mut m {
                *dst = br.read_f32()?;
            }
            if extra > 0 {
                br.skip(extra)?;
            }
            out.push(matrix_to_xform_f32(&m));
        }
    }
    Ok(out)
}

fn srgb_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn read_light_color(props: &Props) -> [f32; 3] {
    match props.get("LightColor") {
        Some(Prop::Native(_, v)) if v.len() >= 3 => {
            // FColor bytes: [B, G, R, A]
            [
                srgb_to_linear(v[2] as f32 / 255.0),
                srgb_to_linear(v[1] as f32 / 255.0),
                srgb_to_linear(v[0] as f32 / 255.0),
            ]
        }
        Some(Prop::Struct(_, s)) => {
            let ch = |k: &str| s.get(k).and_then(Prop::as_f64).unwrap_or(0.0) as f32 / 255.0;
            [
                srgb_to_linear(ch("R")),
                srgb_to_linear(ch("G")),
                srgb_to_linear(ch("B")),
            ]
        }
        _ => [1.0, 1.0, 1.0],
    }
}

fn extract_light(
    name: String,
    class: &str,
    props: &Props,
    world: &ComponentTransform,
) -> Option<IrLight> {
    if props.get("bAffectsWorld").and_then(Prop::as_i64) == Some(0)
        || props.get("bVisible").and_then(Prop::as_i64) == Some(0)
    {
        return None;
    }
    let kind = if class.ends_with("SpotLightComponent") {
        IrLightKind::Spot
    } else if class.ends_with("DirectionalLightComponent") {
        IrLightKind::Directional
    } else if class.ends_with("SkyLightComponent") {
        IrLightKind::Sky
    } else if class.ends_with("PointLightComponent") {
        IrLightKind::Point
    } else {
        return None;
    };

    let mut actor = IrActor::new(&name, class);
    // Lights have no scale channel to carry a reflection.
    to_actor(
        &Xform {
            axes: world.rotation,
            t: world.location,
        },
        &mut actor,
    );

    let default_intensity = match kind {
        IrLightKind::Point | IrLightKind::Spot => 5000.0,
        IrLightKind::Directional => 10.0,
        IrLightKind::Sky => 1.0,
    };
    let raw_intensity = props
        .get("Intensity")
        .and_then(Prop::as_f64)
        .map(|v| v as f32)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(default_intensity);
    let intensity = match kind {
        IrLightKind::Point | IrLightKind::Spot => {
            let is_candelas = props.get("IntensityUnits").is_some_and(|p| {
                p.as_str().is_some_and(|u| u.ends_with("Candelas")) || p.as_i64() == Some(1)
            });
            if is_candelas {
                raw_intensity
            } else {
                raw_intensity / (4.0 * std::f32::consts::PI)
            }
        }
        IrLightKind::Directional | IrLightKind::Sky => raw_intensity,
    };
    let radius = match kind {
        IrLightKind::Point | IrLightKind::Spot => props
            .get("AttenuationRadius")
            .and_then(Prop::as_f64)
            .map(|v| v as f32)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(1000.0),
        IrLightKind::Directional | IrLightKind::Sky => 0.0,
    };
    let inner_cone_deg = props
        .get("InnerConeAngle")
        .and_then(Prop::as_f64)
        .map(|v| v as f32)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);
    let outer_cone_deg = props
        .get("OuterConeAngle")
        .and_then(Prop::as_f64)
        .map(|v| v as f32)
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(44.0);

    Some(IrLight {
        name,
        class: class.to_string(),
        kind,
        location: actor.location,
        rotation: actor.rotation,
        color: read_light_color(props),
        intensity,
        radius,
        inner_cone_deg,
        outer_cone_deg,
        lower_color: None,
        lower_brightness: None,
    })
}

/// Converts one `LandscapeTile` and its decoded `HeightmapTexture` (UE4 R8G8
/// packed 16-bit height) into a triangulated world-space `IrSkeletalMesh`.
pub fn build_landscape_mesh(tile: &LandscapeTile, heightmap: &IrTexture) -> Option<IrSkeletalMesh> {
    let sub_quads = tile.subsection_size_quads as usize;
    let num_subs = tile.num_subsections as usize;
    if !(1..=255).contains(&sub_quads) || !(1..=4).contains(&num_subs) {
        return None;
    }
    let mip = heightmap.mips.first()?;
    let w = mip.width as usize;
    let h = mip.height as usize;
    let pixel_bytes = w.checked_mul(h).and_then(|n| n.checked_mul(4))?;
    if w == 0 || h == 0 || mip.pixels.len() < pixel_bytes {
        return None;
    }

    let total_quads = sub_quads * num_subs;
    let grid = total_quads + 1;
    let sub_stride = sub_quads + 1;
    let u0 = ((tile.heightmap_scale_bias[2] * w as f32).round().max(0.0) as usize).min(w - 1);
    let v0 = ((tile.heightmap_scale_bias[3] * h as f32).round().max(0.0) as usize).min(h - 1);

    let sample_pos = |gx: usize, gy: usize| -> [f32; 3] {
        let sx = (gx / sub_quads).min(num_subs - 1);
        let sy = (gy / sub_quads).min(num_subs - 1);
        let lx = gx - sx * sub_quads;
        let ly = gy - sy * sub_quads;
        let px = u0.saturating_add(sx * sub_stride + lx).min(w - 1);
        let py = v0.saturating_add(sy * sub_stride + ly).min(h - 1);
        let idx = (py * w + px) * 4;
        let raw16 = ((mip.pixels[idx] as u16) << 8) | (mip.pixels[idx + 1] as u16);
        let local_z = (raw16 as f32 - 32768.0) / 128.0;
        let p = rotate_by_axes(&tile.world_axes, [gx as f32, gy as f32, local_z]);
        [
            p[0] + tile.world_origin[0],
            p[1] + tile.world_origin[1],
            p[2] + tile.world_origin[2],
        ]
    };

    // A mirrored X or Y scale turns the grid over; keep the ground facing up.
    let [ax, ay, _] = tile.world_axes;
    let mirrored = ax[0] * ay[1] < ax[1] * ay[0];

    let mut positions = Vec::with_capacity(grid * grid);
    for gy in 0..grid {
        for gx in 0..grid {
            positions.push(sample_pos(gx, gy));
        }
    }

    let sub3 = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let cross = |a: [f32; 3], b: [f32; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let normalize = |v: [f32; 3]| {
        let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        if len > 1e-6 && len.is_finite() {
            [v[0] / len, v[1] / len, v[2] / len]
        } else {
            [0.0, 0.0, 1.0]
        }
    };

    let mut mesh = IrSkeletalMesh::new(tile.name.clone());
    mesh.meters_per_uu = crate::ir::METERS_PER_UU_UE45;
    let inv_q = 1.0 / total_quads as f32;
    for gy in 0..grid {
        for gx in 0..grid {
            let p_l = positions[gy * grid + gx.saturating_sub(1)];
            let p_r = positions[gy * grid + (gx + 1).min(grid - 1)];
            let p_d = positions[gy.saturating_sub(1) * grid + gx];
            let p_u = positions[(gy + 1).min(grid - 1) * grid + gx];
            let (dx, dy) = (sub3(p_r, p_l), sub3(p_u, p_d));
            let n = normalize(if mirrored {
                cross(dy, dx)
            } else {
                cross(dx, dy)
            });
            let mut v = IrVertex::new(
                positions[gy * grid + gx],
                [gx as f32 * inv_q, gy as f32 * inv_q],
            );
            v.normal = n;
            mesh.add_vertex(v);
        }
    }

    for gy in 0..total_quads {
        for gx in 0..total_quads {
            let i00 = (gy * grid + gx) as u32;
            let i10 = (gy * grid + gx + 1) as u32;
            let i01 = ((gy + 1) * grid + gx) as u32;
            let i11 = ((gy + 1) * grid + gx + 1) as u32;
            mesh.indices.extend_from_slice(&if mirrored {
                [i00, i10, i11, i00, i11, i01]
            } else {
                [i00, i11, i10, i00, i01, i11]
            });
        }
    }
    mesh.sections.push(IrMeshSection {
        material_index: -1,
        first_index: 0,
        index_count: mesh.indices.len() as u32,
    });
    Some(mesh)
}

pub(super) fn skeletal_mesh_ref(props: &Props) -> Option<i32> {
    ["SkeletalMesh", "SkinnedAsset"]
        .into_iter()
        .find_map(|key| props.get(key).and_then(Prop::as_object).filter(|&r| r != 0))
}

pub fn read_level(pkg: &Package, data: &[u8]) -> Result<LevelPlacements> {
    let ctx = Ctx::new(pkg)?;
    let class = |i: usize| {
        pkg.exports
            .get(i)
            .map(|e| crate::assets::common::export_class_name(pkg, e))
            .unwrap_or_default()
    };
    let mut cache: HashMap<usize, Option<(Props, u64, usize)>> = HashMap::new();
    let mut read_props_entry = |i: usize| -> Option<(Props, u64, usize)> {
        cache
            .entry(i)
            .or_insert_with(|| {
                let (off, end) = export_slice_and_off(pkg, i, data)?;
                let mut r = BinaryReader::new(&data[..end]);
                r.seek(off);
                let cname = crate::assets::common::export_class_name(pkg, &pkg.exports[i]);
                skip_class_serialization_control(&mut r, &ctx).ok()?;
                let p = ctx.read_object_props(&mut r, &cname).ok()?;
                Some((p, r.position(), end))
            })
            .clone()
    };

    let mut out = LevelPlacements::default();
    for i in 0..pkg.exports.len() {
        let c = class(i);
        let is_instanced = c.ends_with("StaticMeshComponent") && c.contains("Instanced");
        let is_static = c.ends_with("StaticMeshComponent") && !is_instanced;
        let is_skeletal = c.ends_with("SkeletalMeshComponent");
        let is_light = c.ends_with("PointLightComponent")
            || c.ends_with("SpotLightComponent")
            || c.ends_with("DirectionalLightComponent")
            || c.ends_with("SkyLightComponent");
        let is_landscape = c.ends_with("LandscapeComponent");

        if !(is_instanced || is_static || is_skeletal || is_light || is_landscape) {
            continue;
        }

        let name = pkg.exports[i].object_name.clone();
        let Some((props, after_props, export_end)) = read_props_entry(i) else {
            out.skipped
                .push(format!("{name}: properties could not be read"));
            continue;
        };

        let world = compose_world_xform(i, &props, &mut read_props_entry);
        let owner = owner_name(pkg, i);

        if is_light {
            if let Some(light) = extract_light(owner, &c, &props, &world) {
                out.lights.push(light);
            }
            continue;
        }

        let world = world.scaled();
        if is_landscape {
            let Some(tex_ref) = props.get("HeightmapTexture").and_then(Prop::as_object) else {
                continue;
            };
            let (heightmap_export, heightmap_package) = match ObjectRef::from_raw(tex_ref) {
                ObjectRef::Export(ei) => (Some(ei as usize), None),
                ObjectRef::Import(_) => (None, import_path(pkg, tex_ref)),
                ObjectRef::Null => continue,
            };
            if heightmap_export.is_none() && heightmap_package.is_none() {
                continue;
            }
            let subsection_size_quads = props
                .get("SubsectionSizeQuads")
                .and_then(Prop::as_i64)
                .unwrap_or(63)
                .clamp(1, 255) as u32;
            let num_subsections = props
                .get("NumSubsections")
                .and_then(Prop::as_i64)
                .unwrap_or(1)
                .clamp(1, 4) as u32;
            let heightmap_scale_bias =
                vec4_prop(props.get("HeightmapScaleBias"), [0.0, 0.0, 0.0, 0.0]);
            out.landscapes.push(LandscapeTile {
                name: owner,
                world_axes: world.axes,
                world_origin: world.t,
                subsection_size_quads,
                num_subsections,
                heightmap_scale_bias,
                heightmap_export,
                heightmap_package,
            });
            continue;
        }

        let mesh_prop = if is_skeletal {
            skeletal_mesh_ref(&props)
        } else {
            props.get("StaticMesh").and_then(Prop::as_object)
        };
        let Some(mesh_ref) = mesh_prop else {
            continue;
        };
        let Some((mesh_package, mesh_name)) = import_path(pkg, mesh_ref) else {
            out.skipped
                .push(format!("{name}: its mesh is not an imported asset"));
            continue;
        };

        if is_instanced {
            let mut instances = extract_prop_instances(&props);
            if instances.is_empty() && (after_props as usize) < export_end {
                let tail = &data[after_props as usize..export_end];
                if let Ok(bin_insts) = extract_binary_instances(tail, &name, &mut out.skipped) {
                    instances = bin_insts;
                }
            }
            if instances.is_empty() && export_end.saturating_sub(after_props as usize) > 4 {
                out.skipped.push(format!(
                    "{name}: instanced mesh component had {}B trailing data but 0 instances parsed",
                    export_end - (after_props as usize)
                ));
            }
            let hidden = is_hidden(&props);
            for (k, inst_local) in instances.into_iter().enumerate() {
                let mut actor = IrActor::new(format!("{owner}_{k}"), &c);
                to_actor(&compose(&world, &inst_local), &mut actor);
                actor.hidden = hidden;
                out.placements.push(Placement {
                    actor,
                    mesh_package: mesh_package.clone(),
                    mesh_name: mesh_name.clone(),
                });
            }
            continue;
        }

        let mut actor = IrActor::new(owner, c);
        to_actor(&world, &mut actor);
        actor.hidden = is_hidden(&props);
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

    fn vector(key: &str, xyz: [f64; 3]) -> (String, Prop) {
        (key.into(), Prop::Native("Vector".into(), xyz.to_vec()))
    }

    #[test]
    fn light_direction_ignores_mirrored_scale() {
        for scale in [[1., -1., 1.], [1., 1., -1.]] {
            let props = Props(vec![vector("RelativeScale3D", scale)]);
            let world = compose_world_xform(0, &props, &mut |_| None);
            for class in ["SpotLightComponent", "DirectionalLightComponent"] {
                let light = extract_light("light".into(), class, &props, &world).unwrap();
                let [p, y, r] = light.rotation;
                assert!(rotator_axes(p, y, r)[0][0] > 0.999);
            }
        }
    }

    #[test]
    fn absolute_scale_keeps_mirrored_rotation() {
        let parent = Props(vec![vector("RelativeScale3D", [-1., 1., 1.])]);
        let child = Props(vec![
            ("AttachParent".into(), Prop::Object(1)),
            vector("RelativeRotation", [0., 90., 0.]),
            ("bAbsoluteScale".into(), Prop::Bool(true)),
        ]);
        let world = compose_world_xform(1, &child, &mut |_| Some((parent.clone(), 0, 0)));
        assert!(world.rotation[0][1] < -0.999);
        assert_eq!(world.scale, [1.; 3]);
    }

    #[test]
    fn mirrored_nonuniform_scale_keeps_children_attached() {
        let parent = Props(vec![vector("RelativeScale3D", [-2., 1., 1.])]);
        let child = Props(vec![
            ("AttachParent".into(), Prop::Object(1)),
            vector("RelativeRotation", [0., 45., 0.]),
        ]);
        let grandchild = Props(vec![
            ("AttachParent".into(), Prop::Object(2)),
            vector("RelativeLocation", [0., 1., 0.]),
        ]);
        let mut read = |i| {
            Some((
                if i == 0 {
                    parent.clone()
                } else {
                    child.clone()
                },
                0,
                0,
            ))
        };
        let world = compose_world_xform(1, &child, &mut read);
        let [x, y, _] = world.rotation.map(glam::Vec3::from);
        assert!(x.dot(y).abs() < 1e-5);
        let mut actor = IrActor::new("child", "mesh");
        to_actor(&world.scaled(), &mut actor);
        let [p, y, r] = actor.rotation;
        let end = compose_world_xform(2, &grandchild, &mut read);
        for (v, expected) in end.location.into_iter().zip(rotator_axes(p, y, r)[1]) {
            assert!((v - expected * actor.draw_scale3d[1]).abs() < 1e-3);
        }
    }

    #[test]
    fn deep_attachment_includes_root() {
        let node = |i: usize| {
            Props(vec![
                ("AttachParent".into(), Prop::Object(i as i32)),
                vector("RelativeLocation", [1., 0., 0.]),
            ])
        };
        let world = compose_world_xform(33, &node(33), &mut |i| Some((node(i), 0, 0)));
        assert_eq!(world.location[0], 34.);
    }

    #[test]
    fn binary_instance_limit_reports_only_omissions() {
        for n in [MAX_INSTANCES_PER_COMPONENT, MAX_INSTANCES_PER_COMPONENT + 1] {
            let mut bytes = vec![0; 12 + n * 64];
            bytes[4..8].copy_from_slice(&64i32.to_le_bytes());
            bytes[8..12].copy_from_slice(&(n as i32).to_le_bytes());
            let mut skipped = Vec::new();
            let instances = extract_binary_instances(&bytes, "Trees", &mut skipped).unwrap();
            assert_eq!(instances.len(), MAX_INSTANCES_PER_COMPONENT);
            if n == MAX_INSTANCES_PER_COMPONENT {
                assert!(skipped.is_empty());
            } else {
                assert_eq!(skipped, ["Trees: omitted 1 of 200001 instances"]);
            }
        }
    }

    #[test]
    fn zero_scale_preserves_visible_axes() {
        let rows = rotator_axes(1700, 8192, -3200);
        for missing in 0..3 {
            let mut axes = rows;
            axes[missing] = [0.; 3];
            let mut actor = IrActor::new("flat", "mesh");
            to_actor(&Xform { axes, t: [0.; 3] }, &mut actor);
            let [p, y, r] = actor.rotation;
            for (a, b) in rotator_axes(p, y, r)
                .into_iter()
                .flatten()
                .zip(rows.into_iter().flatten())
            {
                assert!((a - b).abs() < 1e-3);
            }
            assert_eq!(actor.draw_scale3d[missing], 0.);
        }
    }

    #[test]
    fn landscape_faces_follow_normals() {
        for scale in [[1., 1., 1.], [-1., 1., 1.], [1., -1., 1.], [1., 1., -1.]] {
            landscape_faces_up(scale);
        }
    }

    fn landscape_faces_up(scale: [f32; 3]) {
        let axes = rotator_axes(0, 8192, 0);
        let tile = LandscapeTile {
            name: "flat".into(),
            world_axes: [0, 1, 2].map(|i| axes[i].map(|c| c * scale[i])),
            world_origin: [0.; 3],
            subsection_size_quads: 1,
            num_subsections: 1,
            heightmap_scale_bias: [0.; 4],
            heightmap_export: None,
            heightmap_package: None,
        };
        let mut tex = IrTexture::new("HM");
        tex.push_mip(crate::ir::IrTextureMip::new(2, 2, [128, 0, 0, 255].repeat(4)).unwrap())
            .unwrap();
        let mesh = build_landscape_mesh(&tile, &tex).unwrap();
        assert_eq!(mesh.indices.len(), 6);
        for tri in mesh.indices.as_chunks::<3>().0 {
            let [a, b, c] =
                [0, 1, 2].map(|i| glam::Vec3::from(mesh.vertices[tri[i] as usize].position));
            let normal = glam::Vec3::from(mesh.vertices[tri[0] as usize].normal);
            assert!(normal.z > 0.);
            assert!((c - a).cross(b - a).dot(normal) > 0.);
        }
    }

    #[test]
    fn absolute_channels_apply_at_each_attachment() {
        let parent = Props(vec![
            vector("RelativeLocation", [10.0, 0.0, 0.0]),
            vector("RelativeRotation", [0.0, 90.0, 0.0]),
            vector("RelativeScale3D", [2.0; 3]),
        ]);
        for flag in ["bAbsoluteLocation", "bAbsoluteRotation", "bAbsoluteScale"] {
            let child = Props(vec![
                ("AttachParent".into(), Prop::Object(1)),
                vector("RelativeLocation", [1.0, 0.0, 0.0]),
                (flag.into(), Prop::Bool(true)),
            ]);
            let world =
                compose_world_xform(1, &child, &mut |_| Some((parent.clone(), 0, 0))).scaled();
            let (t, axis): ([f32; 3], [f32; 3]) = match flag {
                "bAbsoluteLocation" => ([1.0, 0.0, 0.0], [0.0, 2.0, 0.0]),
                "bAbsoluteRotation" => ([10.0, 2.0, 0.0], [2.0, 0.0, 0.0]),
                _ => ([10.0, 2.0, 0.0], [0.0, 1.0, 0.0]),
            };
            for (actual, expected) in [(world.t, t), (world.axes[0], axis)] {
                assert!(actual
                    .into_iter()
                    .zip(expected)
                    .all(|(a, b)| (a - b).abs() < 1e-4));
            }
        }
    }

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
            for (back_row, x_row) in back.iter().zip(x.axes) {
                for (&b, &want) in back_row.iter().zip(&x_row) {
                    assert!((b * 2.0 - want).abs() < 1e-3);
                }
            }
            assert!((a.draw_scale3d[0] - 2.0).abs() < 1e-4);
        }
    }

    #[test]
    fn mirrored_actor_round_trips_each_scaled_axis() {
        let rows = rotator_axes(1700, 8000, -3200);
        for mirrored in 0..3 {
            let mut scale = [2.0, 3.0, 4.0];
            scale[mirrored] *= -1.0;
            let axes = [0, 1, 2].map(|i| rows[i].map(|v| v * scale[i]));
            let mut actor = IrActor::new("mirror", "mesh");
            to_actor(&Xform { axes, t: [0.0; 3] }, &mut actor);
            let [p, y, r] = actor.rotation;
            for ((row, s), want) in rotator_axes(p, y, r)
                .into_iter()
                .zip(actor.draw_scale3d)
                .zip(axes)
            {
                for (v, expected) in row.into_iter().zip(want) {
                    assert!((v * s - expected).abs() < 1e-3);
                }
            }
        }
    }

    #[test]
    fn read_level_handles_oob_outer_and_attach_cycles() {
        use crate::package::{
            EngineGeneration, ExportEntry, ImportEntry, NameTableEntry, PackageHeader,
        };
        // Minimal UE4.18 package with two StaticMeshComponent exports whose
        // AttachParent forms a 2-node cycle and whose outer is out of bounds.
        let names: Vec<NameTableEntry> = [
            "None",
            "StaticMesh",
            "AttachParent",
            "RelativeLocation",
            "ObjectProperty",
            "StructProperty",
            "Vector",
        ]
        .into_iter()
        .map(|s| NameTableEntry {
            name: s.into(),
            ..Default::default()
        })
        .collect();
        // Build tagged property blobs for export 0 and export 1:
        // StaticMesh = import 0 (raw -1), AttachParent = export 1/0 (raw 2 / 1),
        // RelativeLocation = Vector(10, 0, 0).
        let mut data = Vec::new();
        let write_fname = |buf: &mut Vec<u8>, idx: i32| {
            buf.extend_from_slice(&idx.to_le_bytes());
            buf.extend_from_slice(&0i32.to_le_bytes());
        };
        let write_comp = |buf: &mut Vec<u8>, attach_raw: i32| -> i64 {
            let off = buf.len() as i64;
            // StaticMesh (ObjectProperty, size 4)
            write_fname(buf, 1);
            write_fname(buf, 4);
            buf.extend_from_slice(&4i32.to_le_bytes());
            buf.extend_from_slice(&0i32.to_le_bytes());
            buf.push(0); // HasPropertyGuid = 0
            buf.extend_from_slice(&(-1i32).to_le_bytes());
            // AttachParent (ObjectProperty, size 4)
            write_fname(buf, 2);
            write_fname(buf, 4);
            buf.extend_from_slice(&4i32.to_le_bytes());
            buf.extend_from_slice(&0i32.to_le_bytes());
            buf.push(0); // HasPropertyGuid = 0
            buf.extend_from_slice(&attach_raw.to_le_bytes());
            // RelativeLocation (StructProperty Vector, size 12)
            write_fname(buf, 3);
            write_fname(buf, 5);
            buf.extend_from_slice(&12i32.to_le_bytes());
            buf.extend_from_slice(&0i32.to_le_bytes());
            write_fname(buf, 6);
            buf.extend_from_slice(&[0u8; 16]);
            buf.push(0); // HasPropertyGuid = 0
            buf.extend_from_slice(&10.0f32.to_le_bytes());
            buf.extend_from_slice(&0.0f32.to_le_bytes());
            buf.extend_from_slice(&0.0f32.to_le_bytes());
            // None
            write_fname(buf, 0);
            off
        };
        let off0 = write_comp(&mut data, 2); // AttachParent -> export index 1
        let off1 = write_comp(&mut data, 1); // AttachParent -> export index 0 (cycle)

        let pkg = Package {
            header: PackageHeader {
                tag: crate::package::PACKAGE_FILE_TAG,
                generation: EngineGeneration::Ue4,
                version: 514,
                licensee_version: 0,
                legacy_file_version: -7,
                file_version_ue4: 514,
                file_version_ue5: 0,
                total_header_size: 0,
                custom_versions: Vec::new(),
                folder_name: String::new(),
                package_flags: 0,
                name_count: names.len() as i32,
                name_offset: 0,
                export_count: 2,
                export_offset: 0,
                import_count: 2,
                import_offset: 0,
                depends_offset: None,
                guid: None,
                generations: Vec::new(),
                engine_version: None,
                cooker_version: None,
                compression_flags: None,
                compressed_chunks: Vec::new(),
                bulk_data_start_offset: 0,
                unversioned: false,
                soft_object_path_count: 0,
            },
            names,
            imports: vec![
                ImportEntry {
                    class_package: "/Script/Engine".into(),
                    class_name: "StaticMesh".into(),
                    outer: ObjectRef::Import(1),
                    object_name: "SM_Box".into(),
                },
                ImportEntry {
                    class_package: "/Script/CoreUObject".into(),
                    class_name: "Package".into(),
                    outer: ObjectRef::Null,
                    object_name: "/Game/SM_Box".into(),
                },
                ImportEntry {
                    class_package: "/Script/CoreUObject".into(),
                    class_name: "Class".into(),
                    outer: ObjectRef::Null,
                    object_name: "StaticMeshComponent".into(),
                },
            ],
            exports: vec![
                ExportEntry {
                    class: ObjectRef::Import(2),
                    super_field: ObjectRef::Null,
                    archetype: ObjectRef::Null,
                    outer: ObjectRef::Export(999), // out-of-bounds outer
                    object_name: "CompA".into(),
                    flags: 0,
                    serial_size: off1 - off0,
                    serial_offset: off0,
                },
                ExportEntry {
                    class: ObjectRef::Import(2),
                    super_field: ObjectRef::Null,
                    archetype: ObjectRef::Null,
                    outer: ObjectRef::Export(999),
                    object_name: "CompB".into(),
                    flags: 0,
                    serial_size: (data.len() as i64) - off1,
                    serial_offset: off1,
                },
            ],
            reverse_bytes: false,
            source_dir: None,
        };
        let lvl = read_level(&pkg, &data).unwrap();
        assert_eq!(lvl.placements.len(), 2);
        // CompA composes only once with CompB (10 + 10 = 20), not 32x around the cycle.
        assert!((lvl.placements[0].actor.location[0] - 20.0).abs() < 1e-4);
        assert_eq!(lvl.placements[0].actor.name, "CompA");

        // UE5.4 tagged UObject with an override operation and one object ref.
        let mut pkg = pkg;
        pkg.header.file_version_ue5 = 1012;
        pkg.exports.truncate(1);
        let mut data = vec![2, 1];
        write_fname(&mut data, 1);
        write_fname(&mut data, 4);
        data.extend(0i32.to_le_bytes()); // type parameters
        data.extend(4i32.to_le_bytes());
        data.push(0); // tag flags
        data.extend((-1i32).to_le_bytes());
        write_fname(&mut data, 0);
        pkg.exports[0].serial_size = data.len() as i64;
        assert_eq!(read_level(&pkg, &data).unwrap().placements.len(), 1);
    }

    #[test]
    fn extracts_instanced_skeletal_lights_and_landscape_mesh() {
        use crate::package::{
            EngineGeneration, ExportEntry, ImportEntry, NameTableEntry, PackageHeader,
        };

        let names: Vec<NameTableEntry> = [
            "None",
            "StaticMesh",
            "SkeletalMesh",
            "ObjectProperty",
            "RelativeLocation",
            "StructProperty",
            "Vector",
            "LightColor",
            "Color",
            "Intensity",
            "FloatProperty",
            "AttenuationRadius",
            "OuterConeAngle",
            "bAffectsWorld",
            "BoolProperty",
            "HeightmapTexture",
            "SubsectionSizeQuads",
            "IntProperty",
            "NumSubsections",
        ]
        .into_iter()
        .map(|s| NameTableEntry {
            name: s.into(),
            ..Default::default()
        })
        .collect();

        let write_fname = |buf: &mut Vec<u8>, idx: i32| {
            buf.extend_from_slice(&idx.to_le_bytes());
            buf.extend_from_slice(&0i32.to_le_bytes());
        };
        let write_obj = |buf: &mut Vec<u8>, name: i32, val: i32| {
            write_fname(buf, name);
            write_fname(buf, 3); // ObjectProperty
            buf.extend_from_slice(&4i32.to_le_bytes());
            buf.extend_from_slice(&0i32.to_le_bytes());
            buf.push(0);
            buf.extend_from_slice(&val.to_le_bytes());
        };
        let write_float = |buf: &mut Vec<u8>, name: i32, val: f32| {
            write_fname(buf, name);
            write_fname(buf, 10); // FloatProperty
            buf.extend_from_slice(&4i32.to_le_bytes());
            buf.extend_from_slice(&0i32.to_le_bytes());
            buf.push(0);
            buf.extend_from_slice(&val.to_le_bytes());
        };
        let write_int = |buf: &mut Vec<u8>, name: i32, val: i32| {
            write_fname(buf, name);
            write_fname(buf, 17); // IntProperty
            buf.extend_from_slice(&4i32.to_le_bytes());
            buf.extend_from_slice(&0i32.to_le_bytes());
            buf.push(0);
            buf.extend_from_slice(&val.to_le_bytes());
        };
        let write_bool = |buf: &mut Vec<u8>, name: i32, val: u8| {
            write_fname(buf, name);
            write_fname(buf, 14); // BoolProperty
            buf.extend_from_slice(&0i32.to_le_bytes());
            buf.extend_from_slice(&0i32.to_le_bytes());
            buf.push(val);
            buf.push(0); // property guid flag
        };

        let mut data = Vec::new();

        // Export 0: FoliageInstancedStaticMeshComponent with cooked 80B PerInstanceSMData (2 instances)
        let off0 = data.len() as i64;
        write_obj(&mut data, 1, -1); // StaticMesh -> SM_Box
        write_fname(&mut data, 0); // None
        data.extend_from_slice(&0i32.to_le_bytes()); // skip_object_guid
        data.extend_from_slice(&1i32.to_le_bytes()); // bCooked = 1
        data.extend_from_slice(&80i32.to_le_bytes()); // elem_size = 80
        data.extend_from_slice(&2i32.to_le_bytes()); // 2 instances
        for x_off in [100.0f32, 250.0f32] {
            let m: [f32; 16] = [
                1.0, 0.0, 0.0, 0.0, // row 0
                0.0, 1.0, 0.0, 0.0, // row 1
                0.0, 0.0, 1.0, 0.0, // row 2
                x_off, 5.0, 6.0, 1.0, // translation
            ];
            for f in m {
                data.extend_from_slice(&f.to_le_bytes());
            }
            data.extend_from_slice(&[0u8; 16]); // LightmapUVBias + ShadowmapUVBias
        }

        // Export 1: SkeletalMeshComponent
        let off1 = data.len() as i64;
        write_obj(&mut data, 2, -2); // SkeletalMesh -> SK_Hero
        write_fname(&mut data, 0);

        // Export 2: SpotLightComponent
        let off2 = data.len() as i64;
        write_float(&mut data, 9, 2500.0); // Intensity
        write_float(&mut data, 11, 750.0); // AttenuationRadius
        write_float(&mut data, 12, 30.0); // OuterConeAngle
                                          // LightColor: StructProperty Color [B=0, G=128, R=255, A=255]
        write_fname(&mut data, 7);
        write_fname(buf_mut(&mut data), 5);
        data.extend_from_slice(&4i32.to_le_bytes());
        data.extend_from_slice(&0i32.to_le_bytes());
        write_fname(&mut data, 8);
        data.extend_from_slice(&[0u8; 16]);
        data.push(0);
        data.extend_from_slice(&[0u8, 128u8, 255u8, 255u8]);
        write_fname(&mut data, 0);

        // Export 3: PointLightComponent with bAffectsWorld = false (skipped!)
        let off3 = data.len() as i64;
        write_bool(&mut data, 13, 0);
        write_fname(&mut data, 0);

        // Export 4: LandscapeComponent referencing internal Texture2D export 5
        let off4 = data.len() as i64;
        write_obj(&mut data, 15, 6); // Export index 5 -> 1-based raw +6
        write_int(&mut data, 16, 2); // SubsectionSizeQuads = 2
        write_int(&mut data, 18, 1); // NumSubsections = 1
        write_fname(&mut data, 0);

        fn buf_mut(b: &mut Vec<u8>) -> &mut Vec<u8> {
            b
        }

        let pkg = Package {
            header: PackageHeader {
                tag: crate::package::PACKAGE_FILE_TAG,
                generation: EngineGeneration::Ue4,
                version: 514,
                licensee_version: 0,
                legacy_file_version: -7,
                file_version_ue4: 514,
                file_version_ue5: 0,
                total_header_size: 0,
                custom_versions: Vec::new(),
                folder_name: String::new(),
                package_flags: 0,
                name_count: names.len() as i32,
                name_offset: 0,
                export_count: 5,
                export_offset: 0,
                import_count: 8,
                import_offset: 0,
                depends_offset: None,
                guid: None,
                generations: Vec::new(),
                engine_version: None,
                cooker_version: None,
                compression_flags: None,
                compressed_chunks: Vec::new(),
                bulk_data_start_offset: 0,
                unversioned: false,
                soft_object_path_count: 0,
            },
            names,
            imports: vec![
                ImportEntry {
                    class_package: "/Script/Engine".into(),
                    class_name: "StaticMesh".into(),
                    outer: ObjectRef::Import(2),
                    object_name: "SM_Box".into(),
                },
                ImportEntry {
                    class_package: "/Script/Engine".into(),
                    class_name: "SkeletalMesh".into(),
                    outer: ObjectRef::Import(2),
                    object_name: "SK_Hero".into(),
                },
                ImportEntry {
                    class_package: "/Script/CoreUObject".into(),
                    class_name: "Package".into(),
                    outer: ObjectRef::Null,
                    object_name: "/Game/Env/Props".into(),
                },
                ImportEntry {
                    class_package: "/Script/CoreUObject".into(),
                    class_name: "Class".into(),
                    outer: ObjectRef::Null,
                    object_name: "FoliageInstancedStaticMeshComponent".into(),
                },
                ImportEntry {
                    class_package: "/Script/CoreUObject".into(),
                    class_name: "Class".into(),
                    outer: ObjectRef::Null,
                    object_name: "SkeletalMeshComponent".into(),
                },
                ImportEntry {
                    class_package: "/Script/CoreUObject".into(),
                    class_name: "Class".into(),
                    outer: ObjectRef::Null,
                    object_name: "SpotLightComponent".into(),
                },
                ImportEntry {
                    class_package: "/Script/CoreUObject".into(),
                    class_name: "Class".into(),
                    outer: ObjectRef::Null,
                    object_name: "PointLightComponent".into(),
                },
                ImportEntry {
                    class_package: "/Script/CoreUObject".into(),
                    class_name: "Class".into(),
                    outer: ObjectRef::Null,
                    object_name: "LandscapeComponent".into(),
                },
            ],
            exports: vec![
                ExportEntry {
                    class: ObjectRef::Import(3),
                    super_field: ObjectRef::Null,
                    archetype: ObjectRef::Null,
                    outer: ObjectRef::Null,
                    object_name: "Foliage0".into(),
                    flags: 0,
                    serial_size: off1 - off0,
                    serial_offset: off0,
                },
                ExportEntry {
                    class: ObjectRef::Import(4),
                    super_field: ObjectRef::Null,
                    archetype: ObjectRef::Null,
                    outer: ObjectRef::Null,
                    object_name: "HeroSkel".into(),
                    flags: 0,
                    serial_size: off2 - off1,
                    serial_offset: off1,
                },
                ExportEntry {
                    class: ObjectRef::Import(5),
                    super_field: ObjectRef::Null,
                    archetype: ObjectRef::Null,
                    outer: ObjectRef::Null,
                    object_name: "Spot0".into(),
                    flags: 0,
                    serial_size: off3 - off2,
                    serial_offset: off2,
                },
                ExportEntry {
                    class: ObjectRef::Import(6),
                    super_field: ObjectRef::Null,
                    archetype: ObjectRef::Null,
                    outer: ObjectRef::Null,
                    object_name: "HiddenPoint".into(),
                    flags: 0,
                    serial_size: off4 - off3,
                    serial_offset: off3,
                },
                ExportEntry {
                    class: ObjectRef::Import(7),
                    super_field: ObjectRef::Null,
                    archetype: ObjectRef::Null,
                    outer: ObjectRef::Null,
                    object_name: "Land0".into(),
                    flags: 0,
                    serial_size: (data.len() as i64) - off4,
                    serial_offset: off4,
                },
            ],
            reverse_bytes: false,
            source_dir: None,
        };

        let lvl = read_level(&pkg, &data).unwrap();
        assert_eq!(lvl.placements.len(), 3); // 2 foliage instances + 1 skeletal mesh
        assert_eq!(lvl.placements[0].actor.name, "Foliage0_0");
        assert!((lvl.placements[0].actor.location[0] - 100.0).abs() < 1e-4);
        assert_eq!(lvl.placements[1].actor.name, "Foliage0_1");
        assert!((lvl.placements[1].actor.location[0] - 250.0).abs() < 1e-4);
        assert_eq!(lvl.placements[2].mesh_name, "SK_Hero");

        assert_eq!(lvl.lights.len(), 1);
        assert_eq!(lvl.lights[0].kind, IrLightKind::Spot);
        assert!((lvl.lights[0].intensity - (2500.0 / (4.0 * std::f32::consts::PI))).abs() < 1e-4);
        assert!((lvl.lights[0].color[0] - 1.0).abs() < 1e-4);
        assert!(lvl.lights[0].color[2] < 1e-4);

        assert_eq!(lvl.landscapes.len(), 1);
        assert_eq!(lvl.landscapes[0].heightmap_export, Some(5));

        // Verify landscape heightmap reconstruction: 3x3 grid, center pixel raised by +128 units (raw16 = 32768 + 16384 = 49152 = 0xC000)
        let mut rgba = [128u8, 0, 128, 128].repeat(9);
        rgba[4 * 4] = 0xC0;
        rgba[4 * 4 + 1] = 0x00;
        let mut tex = IrTexture::new("HM");
        tex.push_mip(crate::ir::IrTextureMip::new(3, 3, rgba).unwrap())
            .unwrap();
        let mesh = build_landscape_mesh(&lvl.landscapes[0], &tex).unwrap();
        assert_eq!(mesh.vertices.len(), 9);
        assert_eq!(mesh.indices.len(), 24); // 4 quads * 2 tris * 3
        assert!((mesh.vertices[4].position[2] - 128.0).abs() < 1e-4);
        assert!(mesh.vertices.iter().all(|v| v.normal[2] > 0.0));
    }

    #[test]
    fn maps_world_partition_external_actor_prefixes_and_walks_disk() {
        assert_eq!(
            external_actor_prefix_for_map("MyGame/Content/Maps/OpenWorld.umap").as_deref(),
            Some("MyGame/Content/__ExternalActors__/Maps/OpenWorld/")
        );
        assert_eq!(
            external_actor_prefix_for_map("/Game/Maps/OpenWorld.umap").as_deref(),
            Some("/Game/__ExternalActors__/Maps/OpenWorld/")
        );
        assert_eq!(
            external_actor_prefix_for_map("Content/Maps/Test.umap").as_deref(),
            Some("content/__ExternalActors__/Maps/Test/")
        );
        assert!(external_actor_prefix_for_map("/Game/Meshes/SM_Box.uasset").is_none());

        let root = std::env::temp_dir().join(format!("unrealizer-wp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let map_path = root.join("Content/Maps/ZoneA.umap");
        let ext_dir = root.join("Content/__ExternalActors__/Maps/ZoneA/1/AB");
        std::fs::create_dir_all(map_path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(&map_path, b"").unwrap();
        std::fs::write(ext_dir.join("Actor1.uasset"), b"").unwrap();
        std::fs::write(ext_dir.join("Actor1.uexp"), b"").unwrap();
        let found = external_actor_files_on_disk(&map_path);
        assert_eq!(found, vec![ext_dir.join("Actor1.uasset")]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
