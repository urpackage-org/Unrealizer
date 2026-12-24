// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE2 Matinee scenes (UT2003/UT2004, Unreal II, UC1, UC2): a map's
//! `SceneManager` actors with their `MatAction` list, each action's target
//! `InterpolationPoint`, and the sub actions that run during it (FOV, fades,
//! game speed, camera orientation, shake).
//!
//! Field layout: the `Engine` script classes (`SceneManager`, `MatAction`,
//! `ActionMoveCamera`, `MatSubAction`, `SubAction*`, `MatObject.Orientation`).
//! This module only reads the data; evaluating a scene into a camera path is
//! done by the movie code that consumes [`MatineeScene`].

use std::collections::HashMap;

use serde::Serialize;

use crate::assets::common::{
    export_class_name, export_reader, format_name, read_property_list_ue12, skip_state_frame,
    PkgReader, Ue12Property,
};
use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};
use crate::package::{EngineGeneration, ObjectRef, Package};

const PROP_ARRAY: u8 = 9;
const PROP_STRUCT: u8 = 10;

/// One `SceneManager` and everything its actions point at.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MatineeScene {
    /// Export name (`SceneManager0`).
    pub name: String,
    /// `Tag`: what triggers it in game.
    pub tag: Option<String>,
    /// `AFFECT_ViewportCamera` (false) or `AFFECT_Actor` (true).
    pub affects_actor: bool,
    pub affected_actor: Option<String>,
    pub looping: bool,
    pub cinematic_view: bool,
    pub next_scene_tag: Option<String>,
    pub actions: Vec<MatAction>,
}

impl MatineeScene {
    /// Seconds the scene takes at normal speed (sum of action durations).
    pub fn total_time(&self) -> f32 {
        self.actions.iter().map(|a| a.duration.max(0.0)).sum()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActionKind {
    MoveCamera,
    Pause,
    /// Any other action class (game-specific ones, e.g. UC2 bone attach).
    Other,
}

/// `PATHSTYLE_Linear` / `PATHSTYLE_Bezier`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum PathStyle {
    #[default]
    Linear,
    Bezier,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MatAction {
    pub name: String,
    pub class: String,
    pub kind: ActionKind,
    pub path_style: PathStyle,
    /// Where this action moves to (or waits at).
    pub point: Option<InterpPoint>,
    pub duration: f32,
    pub comment: Option<String>,
    /// Bezier handle, offset from this action's point (leaving it).
    pub start_control: [f32; 3],
    /// Bezier handle, offset from this action's point (arriving).
    pub end_control: [f32; 3],
    pub constant_velocity: bool,
    pub path_velocity: f32,
    pub sub_actions: Vec<SubAction>,
}

/// A placed actor the scene refers to (interpolation point, look target).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InterpPoint {
    pub name: String,
    pub location: [f32; 3],
    /// Pitch, yaw, roll in Unreal units (65536 per turn).
    pub rotation: [i32; 3],
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SubAction {
    pub name: String,
    pub class: String,
    /// Seconds after the owning action starts.
    pub delay: f32,
    pub duration: f32,
    pub kind: SubActionKind,
}

/// `ECamOrientation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CamOrientation {
    #[default]
    None,
    LookAtActor,
    FacePath,
    Interpolate,
    Dolly,
}

impl CamOrientation {
    fn from_byte(b: u8) -> Self {
        match b {
            1 => CamOrientation::LookAtActor,
            2 => CamOrientation::FacePath,
            3 => CamOrientation::Interpolate,
            4 => CamOrientation::Dolly,
            _ => CamOrientation::None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum SubActionKind {
    /// Field of view (horizontal degrees) from `min` to `max`; `min` 0 means
    /// "whatever it is now".
    Fov {
        min: f32,
        max: f32,
    },
    /// Fade towards (`fade_out`) or away from `color` (RGBA 0-255).
    Fade {
        color: [u8; 4],
        fade_out: bool,
    },
    GameSpeed {
        min: f32,
        max: f32,
    },
    SceneSpeed {
        min: f32,
        max: f32,
    },
    Orientation {
        mode: CamOrientation,
        look_at: Option<InterpPoint>,
        ease_in: f32,
        reverse: [bool; 3],
    },
    /// Random rotation offset per frame, Unreal units, (min, max) per axis.
    Shake {
        pitch: [f32; 2],
        yaw: [f32; 2],
        roll: [f32; 2],
    },
    /// Anything else (triggers, subtitles, camera effects).
    Other,
}

/// Every `SceneManager` in a UE2 map, or for UE1 maps (UT99, Unreal) every
/// `InterpolationPoint` camera path, turned into an equivalent scene. Empty
/// when the map has none.
pub fn read_scenes(pkg: &Package, data: &[u8]) -> Result<Vec<MatineeScene>> {
    let mut ctx = Ctx {
        pkg,
        data,
        props: HashMap::new(),
    };
    match pkg.header.generation {
        EngineGeneration::Ue2 => {}
        EngineGeneration::Ue1 => return Ok(interpolation_scenes(&mut ctx)),
        other => {
            return Err(ParseError::NotImplemented {
                offset: 0,
                message: format!(
                    "Matinee scenes are read from UE1 and UE2 maps; this package is {other}"
                ),
            })
        }
    }
    let mut scenes = Vec::new();
    let mut unreadable = None;
    for (i, e) in pkg.exports.iter().enumerate() {
        if !export_class_name(pkg, e).eq_ignore_ascii_case("SceneManager") {
            continue;
        }
        let Some(props) = ctx.props(i) else {
            unreadable.get_or_insert(e);
            continue;
        };
        let mut scene = MatineeScene {
            name: e.object_name.clone(),
            tag: None,
            affects_actor: false,
            affected_actor: None,
            looping: false,
            cinematic_view: false,
            next_scene_tag: None,
            actions: Vec::new(),
        };
        let mut action_refs = Vec::new();
        for p in &props {
            match p.name.as_str() {
                "Tag" => scene.tag = name_value(pkg, p),
                "Affect" => scene.affects_actor = p.as_u8() == Some(1),
                "AffectedActor" => scene.affected_actor = p.as_object().map(|o| ctx.name(o)),
                "bLooping" => scene.looping = p.bool_value,
                "bCinematicView" => scene.cinematic_view = p.bool_value,
                "NextSceneTag" => scene.next_scene_tag = name_value(pkg, p),
                "Actions" => action_refs = object_array(p),
                _ => {}
            }
        }
        scene.actions = action_refs
            .into_iter()
            .filter_map(|o| ctx.action(o))
            .collect();
        scenes.push(scene);
    }
    if scenes.is_empty() {
        if let Some(e) = unreadable {
            return Err(ParseError::InvalidData {
                offset: e.serial_offset.max(0) as u64,
                message: format!("cannot read SceneManager {} properties", e.object_name),
            });
        }
    }
    Ok(scenes)
}

/// One `InterpolationPoint` of a UE1 path.
#[derive(Debug, Clone)]
struct PathPoint {
    point: InterpPoint,
    tag: String,
    position: i32,
    rate: f32,
    fov: f32,
    end_of_path: bool,
    skip_next: bool,
}

/// UE1 has no Matinee: a `SpecialEvent` in its PlayerPath state sends the
/// player along the `InterpolationPoint`s sharing a tag, in `Position`
/// order, at `PhysRate` 1 scaled by each point's `RateModifier`. Each path
/// becomes a scene of camera moves on a smooth curve (Catmull-Rom through
/// the points, written as Bezier control points) with FOV sub actions for
/// `FovModifier`. `bSkipNextPath` jumps over the next leg; a path without
/// `bEndOfPath` closes back on its first point.
fn interpolation_scenes(ctx: &mut Ctx) -> Vec<MatineeScene> {
    let pkg = ctx.pkg;
    let mut points: Vec<PathPoint> = Vec::new();
    for (i, e) in pkg.exports.iter().enumerate() {
        if !export_class_name(pkg, e).eq_ignore_ascii_case("InterpolationPoint") {
            continue;
        }
        let Some(props) = ctx.props(i) else { continue };
        let mut p = PathPoint {
            point: InterpPoint {
                name: e.object_name.clone(),
                location: [0.0; 3],
                rotation: [0; 3],
            },
            tag: "InterpolationPoint".into(),
            position: 0,
            rate: 1.0,
            fov: 1.0,
            end_of_path: false,
            skip_next: false,
        };
        for prop in &props {
            match prop.name.as_str() {
                "Location" => p.point.location = prop.as_vec3().unwrap_or([0.0; 3]),
                "Rotation" => p.point.rotation = prop.as_rotator().unwrap_or([0; 3]),
                "Tag" => p.tag = name_value(pkg, prop).unwrap_or(p.tag),
                "Position" => p.position = prop.as_i32().unwrap_or(0),
                "RateModifier" => p.rate = prop.as_f32().unwrap_or(1.0),
                "FovModifier" => p.fov = prop.as_f32().unwrap_or(1.0),
                "bEndOfPath" => p.end_of_path = prop.bool_value,
                "bSkipNextPath" => p.skip_next = prop.bool_value,
                _ => {}
            }
        }
        points.push(p);
    }
    let mut tags: Vec<String> = Vec::new();
    for p in &points {
        if !tags.iter().any(|t| t.eq_ignore_ascii_case(&p.tag)) {
            tags.push(p.tag.clone());
        }
    }
    tags.into_iter()
        .filter_map(|tag| {
            let mut path: Vec<PathPoint> = points
                .iter()
                .filter(|p| p.tag.eq_ignore_ascii_case(&tag))
                .cloned()
                .collect();
            path.sort_by_key(|p| p.position);
            path_scene(&tag, path)
        })
        .collect()
}

/// Seconds to cross a leg whose rate goes linearly from `r0` to `r1`
/// (alpha advances by `rate * dt`, so time is the integral of 1 / rate).
fn leg_seconds(r0: f32, r1: f32) -> f32 {
    let (r0, r1) = (r0.max(0.01), r1.max(0.01));
    if (r1 - r0).abs() < 1e-4 {
        1.0 / r0
    } else {
        (r1 / r0).ln() / (r1 - r0)
    }
}

fn path_scene(tag: &str, mut path: Vec<PathPoint>) -> Option<MatineeScene> {
    // The run ends at the first end-of-path point, else loops once.
    if let Some(end) = path.iter().position(|p| p.end_of_path) {
        path.truncate(end + 1);
    } else if path.len() > 1 {
        let first = path[0].clone();
        path.push(first);
    }
    if path.len() < 2 {
        return None;
    }
    let loc = |i: usize| path[i.min(path.len() - 1)].point.location;
    let n = path.len();
    let tangent = |i: usize| -> [f32; 3] {
        let a = loc(i.saturating_sub(1));
        let b = loc((i + 1).min(n - 1));
        vec3::scale(vec3::sub(b, a), 1.0 / 6.0)
    };
    let mut actions = Vec::with_capacity(n);
    for i in 0..n {
        let p = &path[i];
        let t = tangent(i);
        let skip = i > 0 && path[i - 1].skip_next;
        let duration = if i == 0 || skip {
            0.0
        } else {
            leg_seconds(path[i - 1].rate, p.rate)
        };
        let mut sub_actions = Vec::new();
        if i > 0 && !skip {
            sub_actions.push(SubAction {
                name: format!("{}Fov", p.point.name),
                class: "FovModifier".into(),
                delay: 0.0,
                duration,
                kind: SubActionKind::Fov {
                    min: 90.0 * path[i - 1].fov,
                    max: 90.0 * p.fov,
                },
            });
        }
        actions.push(MatAction {
            name: p.point.name.clone(),
            class: "InterpolationPoint".into(),
            kind: ActionKind::MoveCamera,
            path_style: if skip {
                PathStyle::Linear
            } else {
                PathStyle::Bezier
            },
            point: Some(p.point.clone()),
            duration,
            comment: Some(format!("Position {}", p.position)),
            start_control: t,
            end_control: vec3::scale(t, -1.0),
            constant_velocity: false,
            path_velocity: 0.0,
            sub_actions,
        });
    }
    Some(MatineeScene {
        name: format!("{tag} path"),
        tag: Some(tag.to_string()),
        affects_actor: false,
        affected_actor: None,
        looping: false,
        cinematic_view: true,
        next_scene_tag: None,
        actions,
    })
}

/// Tiny vector helpers (core has no math crate).
mod vec3 {
    pub fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
        [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
    }
    pub fn scale(a: [f32; 3], s: f32) -> [f32; 3] {
        [a[0] * s, a[1] * s, a[2] * s]
    }
}

struct Ctx<'a> {
    pkg: &'a Package,
    data: &'a [u8],
    props: HashMap<usize, Option<Vec<Ue12Property>>>,
}

impl Ctx<'_> {
    fn props(&mut self, index: usize) -> Option<Vec<Ue12Property>> {
        let (pkg, data) = (self.pkg, self.data);
        self.props
            .entry(index)
            .or_insert_with(|| {
                let e = pkg.exports.get(index)?;
                let mut r = export_reader(pkg, e, data).ok()?;
                skip_state_frame(&mut r, e).ok()?;
                read_property_list_ue12(&mut r, pkg).ok()
            })
            .clone()
    }

    fn name(&self, o: ObjectRef) -> String {
        crate::assets::common::object_name(self.pkg, o)
    }

    fn class(&self, o: ObjectRef) -> Option<(usize, String)> {
        let ObjectRef::Export(i) = o else { return None };
        let e = self.pkg.exports.get(i as usize)?;
        Some((i as usize, export_class_name(self.pkg, e)))
    }

    /// Location and rotation of a placed actor.
    fn point(&mut self, o: ObjectRef) -> Option<InterpPoint> {
        let (i, _) = self.class(o)?;
        let props = self.props(i)?;
        let mut p = InterpPoint {
            name: self.name(o),
            location: [0.0; 3],
            rotation: [0; 3],
        };
        for prop in &props {
            match prop.name.as_str() {
                "Location" => p.location = prop.as_vec3()?,
                "Rotation" => p.rotation = prop.as_rotator()?,
                _ => {}
            }
        }
        Some(p)
    }

    fn action(&mut self, o: ObjectRef) -> Option<MatAction> {
        let (i, class) = self.class(o)?;
        let props = self.props(i)?;
        let kind = match class.to_ascii_lowercase().as_str() {
            "actionmovecamera" => ActionKind::MoveCamera,
            "actionpause" => ActionKind::Pause,
            _ => ActionKind::Other,
        };
        let mut a = MatAction {
            name: self.name(o),
            class,
            kind,
            path_style: PathStyle::Linear,
            point: None,
            duration: 0.0,
            comment: None,
            // MatAction defaults.
            start_control: [800.0, 800.0, 0.0],
            end_control: [-800.0, -800.0, 0.0],
            constant_velocity: false,
            path_velocity: 0.0,
            sub_actions: Vec::new(),
        };
        let mut subs = Vec::new();
        for p in &props {
            match p.name.as_str() {
                "IntPoint" => {
                    a.point = p
                        .as_object()
                        .filter(|o| !o.is_null())
                        .and_then(|o| self.point(o))
                }
                "Duration" => a.duration = p.as_f32().unwrap_or(0.0),
                "Comment" => a.comment = string_value(self.pkg, p),
                "PathStyle" => {
                    a.path_style = if p.as_u8() == Some(1) {
                        PathStyle::Bezier
                    } else {
                        PathStyle::Linear
                    }
                }
                "StartControlPoint" => a.start_control = p.as_vec3().unwrap_or(a.start_control),
                "EndControlPoint" => a.end_control = p.as_vec3().unwrap_or(a.end_control),
                "bConstantPathVelocity" => a.constant_velocity = p.bool_value,
                "PathVelocity" => a.path_velocity = p.as_f32().unwrap_or(0.0),
                "SubActions" => subs = object_array(p),
                _ => {}
            }
        }
        a.sub_actions = subs
            .into_iter()
            .filter_map(|o| self.sub_action(o))
            .collect();
        Some(a)
    }

    fn sub_action(&mut self, o: ObjectRef) -> Option<SubAction> {
        let (i, class) = self.class(o)?;
        let props = self.props(i)?;
        let mut s = SubAction {
            name: self.name(o),
            class: class.clone(),
            delay: 0.0,
            duration: 0.0,
            kind: SubActionKind::Other,
        };
        let get = |n: &str| props.iter().find(|p| p.name.eq_ignore_ascii_case(n));
        if let Some(p) = get("Delay") {
            s.delay = p.as_f32().unwrap_or(0.0);
        }
        if let Some(p) = get("Duration") {
            s.duration = p.as_f32().unwrap_or(0.0);
        }
        let range = |p: Option<&Ue12Property>| p.map_or([0.0; 2], |p| self.range(p));
        s.kind = match class.to_ascii_lowercase().as_str() {
            "subactionfov" => {
                let [min, max] = range(get("FOV"));
                SubActionKind::Fov { min, max }
            }
            "subactiongamespeed" => {
                let [min, max] = range(get("GameSpeed"));
                SubActionKind::GameSpeed { min, max }
            }
            "subactionscenespeed" => {
                let [min, max] = range(get("SceneSpeed"));
                SubActionKind::SceneSpeed { min, max }
            }
            "subactionfade" => SubActionKind::Fade {
                color: get("FadeColor").map_or([0, 0, 0, 255], color_value),
                fade_out: get("bFadeOut").is_some_and(|p| p.bool_value),
            },
            "subactioncamerashake" => {
                let fields = get("Shake")
                    .map(|p| self.struct_fields(p))
                    .unwrap_or_default();
                let axis = |n: &str| {
                    fields
                        .iter()
                        .find(|f| f.name.eq_ignore_ascii_case(n))
                        .map_or([0.0; 2], |f| self.range(f))
                };
                SubActionKind::Shake {
                    pitch: axis("X"),
                    yaw: axis("Y"),
                    roll: axis("Z"),
                }
            }
            "subactionorientation" => {
                let fields = get("CamOrientation")
                    .map(|p| self.struct_fields(p))
                    .unwrap_or_default();
                let mut mode = CamOrientation::None;
                let mut look_at = None;
                let mut ease_in = 0.0;
                let mut reverse = [false; 3];
                for f in &fields {
                    match f.name.to_ascii_lowercase().as_str() {
                        "camorientation" => {
                            mode = CamOrientation::from_byte(f.as_u8().unwrap_or(0))
                        }
                        "lookat" => {
                            look_at = f
                                .as_object()
                                .filter(|o| !o.is_null())
                                .and_then(|o| self.point(o))
                        }
                        "easeintime" => ease_in = f.as_f32().unwrap_or(0.0),
                        "breversepitch" => reverse[0] = f.as_i32().unwrap_or(0) != 0,
                        "breverseyaw" => reverse[1] = f.as_i32().unwrap_or(0) != 0,
                        "breverseroll" => reverse[2] = f.as_i32().unwrap_or(0) != 0,
                        _ => {}
                    }
                }
                SubActionKind::Orientation {
                    mode,
                    look_at,
                    ease_in,
                    reverse,
                }
            }
            _ => SubActionKind::Other,
        };
        Some(s)
    }

    /// The fields of a tagged-list struct value (UE2 v118+). Native structs
    /// (UC2, old saves) come back empty.
    fn struct_fields(&self, p: &Ue12Property) -> Vec<Ue12Property> {
        if p.type_id != PROP_STRUCT || p.int32_indices {
            return Vec::new();
        }
        let mut r = PkgReader::new(&p.value, self.pkg);
        read_property_list_ue12(&mut r, self.pkg).unwrap_or_default()
    }

    /// `Range` (Min, Max): a tagged list, or two native floats.
    fn range(&self, p: &Ue12Property) -> [f32; 2] {
        let fields = self.struct_fields(p);
        if fields.is_empty() {
            let f = |i: usize| {
                p.value
                    .get(i * 4..i * 4 + 4)
                    .and_then(|b| b.try_into().ok())
                    .map_or(0.0, f32::from_le_bytes)
            };
            return [f(0), f(1)];
        }
        let get = |n: &str| {
            fields
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(n))
                .and_then(|f| f.as_f32())
                .unwrap_or(0.0)
        };
        [get("Min"), get("Max")]
    }
}

fn color_value(p: &Ue12Property) -> [u8; 4] {
    p.as_color().unwrap_or([0, 0, 0, 255])
}

fn name_value(pkg: &Package, p: &Ue12Property) -> Option<String> {
    let mut r = PkgReader::new(&p.value, pkg);
    let idx = r.read_fname_index().ok()?;
    let name = format_name(pkg, idx);
    (!name.eq_ignore_ascii_case("none")).then_some(name)
}

fn string_value(pkg: &Package, p: &Ue12Property) -> Option<String> {
    let mut r = PkgReader::new(&p.value, pkg);
    r.read_fstring().ok().filter(|s| !s.is_empty())
}

/// Object references of a dynamic array (`count, refs...`), nulls dropped.
fn object_array(p: &Ue12Property) -> Vec<ObjectRef> {
    if p.type_id != PROP_ARRAY {
        return p.as_object().filter(|o| !o.is_null()).into_iter().collect();
    }
    let mut r = BinaryReader::new(&p.value);
    let read = |r: &mut BinaryReader| {
        if p.int32_indices {
            r.read_i32().ok()
        } else {
            crate::package::compact_index::read_compact_index(r).ok()
        }
    };
    let Some(count) = read(&mut r) else {
        return Vec::new();
    };
    (0..count.clamp(0, 4096))
        .map_while(|_| read(&mut r).map(ObjectRef::from_raw))
        .filter(|o| !o.is_null())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(name: &str, position: i32, x: f32, rate: f32) -> PathPoint {
        PathPoint {
            point: InterpPoint {
                name: name.into(),
                location: [x, 0.0, 0.0],
                rotation: [0; 3],
            },
            tag: "Path".into(),
            position,
            rate,
            fov: 1.0,
            end_of_path: false,
            skip_next: false,
        }
    }

    #[test]
    fn unreadable_scene_errors_only_without_a_readable_scene() {
        let mut pkg = Package::parse(&crate::package::build_minimal_ue1_package()).unwrap();
        pkg.header.generation = EngineGeneration::Ue2;
        pkg.header.version = 128;
        pkg.names[0].name = "None".into();
        let data = [0, 1];
        assert!(read_scenes(&pkg, &data).unwrap().is_empty());
        pkg.imports[0].object_name = "SceneManager".into();
        pkg.exports[0].object_name = "Intro".into();
        pkg.exports[0].serial_size = 1;
        assert_eq!(read_scenes(&pkg, &data).unwrap().len(), 1);
        pkg.exports[0].serial_offset = 1;
        assert!(
            matches!(read_scenes(&pkg, &data), Err(ParseError::InvalidData { offset: 1, message }) if message.contains("Intro"))
        );
        let mut good = pkg.exports[0].clone();
        good.serial_offset = 0;
        good.object_name = "Outro".into();
        pkg.exports.push(good);
        let scenes = read_scenes(&pkg, &data).unwrap();
        assert_eq!(scenes.len(), 1);
        assert_eq!(scenes[0].name, "Outro");
    }

    #[test]
    fn fade_color_is_bgra_on_disk() {
        let p = Ue12Property {
            name: "FadeColor".into(),
            type_id: PROP_STRUCT,
            struct_name: Some("Color".into()),
            array_index: 0,
            value: vec![0, 20, 255, 80],
            bool_value: false,
            int32_indices: false,
        };
        assert_eq!(color_value(&p), [255, 20, 0, 80]);
    }

    #[test]
    fn two_point_path_returns_unless_ended() {
        let mut path = vec![pt("A", 0, 0.0, 1.0), pt("B", 1, 1.0, 1.0)];
        let scene = path_scene("Path", path.clone()).unwrap();
        let names: Vec<_> = scene.actions.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["A", "B", "A"]);
        assert_eq!(scene.total_time(), 2.0);
        path[1].end_of_path = true;
        assert_eq!(path_scene("Path", path).unwrap().actions.len(), 2);
    }

    #[test]
    fn leg_time_is_the_integral_of_one_over_rate() {
        assert!((leg_seconds(1.0, 1.0) - 1.0).abs() < 1e-6);
        assert!((leg_seconds(0.5, 0.5) - 2.0).abs() < 1e-6);
        // Rate 1 -> 2: ln(2) seconds, between the two constant-rate times.
        assert!((leg_seconds(1.0, 2.0) - std::f32::consts::LN_2).abs() < 1e-5);
    }

    #[test]
    fn ue1_path_stops_at_end_and_skips_legs() {
        let mut path = vec![
            pt("A", 0, 0.0, 1.0),
            pt("B", 1, 100.0, 1.0),
            pt("C", 2, 200.0, 1.0),
            pt("D", 3, 300.0, 1.0),
        ];
        path[1].skip_next = true;
        path[2].end_of_path = true;
        let scene = path_scene("Path", path).unwrap();
        let names: Vec<&str> = scene.actions.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["A", "B", "C"]);
        let durations: Vec<f32> = scene.actions.iter().map(|a| a.duration).collect();
        assert_eq!(durations, [0.0, 1.0, 0.0]);
        assert_eq!(scene.actions[2].path_style, PathStyle::Linear);
        // Without an end the path closes on its first point.
        let open = path_scene(
            "Path",
            vec![
                pt("A", 0, 0.0, 1.0),
                pt("B", 1, 100.0, 1.0),
                pt("C", 2, 200.0, 1.0),
            ],
        )
        .unwrap();
        assert_eq!(open.actions.last().unwrap().name, "A");
        assert!((open.total_time() - 3.0).abs() < 1e-5);
    }
}
