// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Ready-made movies that need no keyframing: a turntable orbit and a
//! dolly-in reveal around one character, and a flythrough of a map.

use std::path::Path;

use glam::Vec3;
use serde::{Deserialize, Serialize};

use super::{Actor, AnimClip, CameraKey, CameraTrack, FadeKey, Interp, Movie, Title};
use crate::photo;
use crate::scene::Spawn;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Template {
    Orbit,
    Dolly,
    Flythrough,
}

impl Template {
    pub const ALL: [Template; 3] = [Template::Orbit, Template::Dolly, Template::Flythrough];

    pub fn label(self) -> &'static str {
        match self {
            Template::Orbit => "Character orbit",
            Template::Dolly => "Dolly-in reveal",
            Template::Flythrough => "Map flythrough",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Template::Orbit => "The camera circles the character once while it plays an animation",
            Template::Dolly => "Starts wide and low, ends on a close-up of the face",
            Template::Flythrough => "Flies through the map past its player starts",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "orbit" | "turntable" | "hero-orbit" => Some(Template::Orbit),
            "dolly" | "dolly-in" | "reveal" => Some(Template::Dolly),
            "flythrough" | "fly" | "map" => Some(Template::Flythrough),
            _ => None,
        }
    }
}

fn fade_in_out(duration: f32) -> Vec<FadeKey> {
    let k = |t: f32, amount: f32| FadeKey {
        t,
        amount,
        color: [0.0; 3],
    };
    let edge = (duration * 0.08).clamp(0.2, 0.8);
    vec![
        k(0.0, 1.0),
        k(edge, 0.0),
        k(duration - edge, 0.0),
        k(duration, 1.0),
    ]
}

fn character_actor(source: &Path, asset: Option<&str>, anim: Option<&str>) -> Actor {
    Actor {
        id: asset.unwrap_or("subject").to_string(),
        source: source.to_path_buf(),
        asset: asset.map(str::to_string),
        anims: anim
            .map(|name| {
                vec![AnimClip {
                    name: name.to_string(),
                    ..Default::default()
                }]
            })
            .unwrap_or_default(),
        ..Default::default()
    }
}

/// Distance that fits `height` in the frame with a lens of `focal_mm`.
fn fit_distance(height: f32, focal_mm: f32) -> f32 {
    let fov = photo::focal_to_fov(focal_mm);
    height * 0.62 / (fov * 0.5).tan()
}

/// The camera circles the character `turns` times in `duration` seconds.
/// `height` is the character's height (Unreal units); it stands at the
/// origin facing +X.
pub fn orbit(
    source: &Path,
    asset: Option<&str>,
    anim: Option<&str>,
    height: f32,
    duration: f32,
    turns: f32,
) -> Movie {
    let h = height.max(1.0);
    let focal = 50.0;
    let dist = fit_distance(h, focal);
    let center = Vec3::new(0.0, 0.0, h * 0.52);
    let steps = ((turns.abs() * 12.0).ceil() as usize).max(4);
    let keys = (0..=steps)
        .map(|i| {
            let u = i as f32 / steps as f32;
            let a = (30.0 + 360.0 * turns * u).to_radians();
            let eye = center + Vec3::new(a.cos() * dist, a.sin() * dist, h * 0.12);
            CameraKey {
                t: duration * u,
                pos: eye.to_array(),
                look_at: Some(center.to_array()),
                focal_mm: Some(focal),
                focus: Some(eye.distance(center)),
                ..Default::default()
            }
        })
        .collect();
    let name = asset.unwrap_or("Character");
    Movie {
        title: format!("{name} orbit"),
        duration: Some(duration),
        style: Some("cinematic".into()),
        actors: vec![character_actor(source, asset, anim)],
        cameras: vec![CameraTrack {
            id: "orbit".into(),
            interp: Interp::Smooth,
            keys,
        }],
        fade: fade_in_out(duration),
        titles: vec![Title {
            start: duration * 0.12,
            end: duration * 0.55,
            text: name.to_uppercase(),
            ..Default::default()
        }],
        source: Some("Preset: character orbit".into()),
        ..Default::default()
    }
}

/// Wide and low to a close-up of the face.
pub fn dolly(
    source: &Path,
    asset: Option<&str>,
    anim: Option<&str>,
    height: f32,
    duration: f32,
) -> Movie {
    let h = height.max(1.0);
    let body = Vec3::new(0.0, 0.0, h * 0.5);
    let head = Vec3::new(0.0, 0.0, h * 0.9);
    let at = |deg: f32, dist: f32, z: f32| {
        let a = deg.to_radians();
        Vec3::new(a.cos() * dist, a.sin() * dist, z)
    };
    let key = |t: f32, eye: Vec3, look: Vec3, focal: f32| CameraKey {
        t,
        pos: eye.to_array(),
        look_at: Some(look.to_array()),
        focal_mm: Some(focal),
        focus: Some(eye.distance(look)),
        ..Default::default()
    };
    let wide = fit_distance(h * 1.3, 35.0);
    let close = fit_distance(h * 0.28, 85.0);
    let keys = vec![
        key(0.0, at(35.0, wide, h * 0.25), body, 35.0),
        key(
            duration * 0.55,
            at(22.0, (wide + close) * 0.45, h * 0.6),
            body.lerp(head, 0.6),
            50.0,
        ),
        key(duration, at(12.0, close, h * 0.92), head, 85.0),
    ];
    let name = asset.unwrap_or("Character");
    Movie {
        title: format!("{name} reveal"),
        duration: Some(duration),
        style: Some("cinematic".into()),
        actors: vec![character_actor(source, asset, anim)],
        cameras: vec![CameraTrack {
            id: "dolly".into(),
            interp: Interp::Smooth,
            keys,
        }],
        fade: fade_in_out(duration),
        titles: vec![Title {
            start: duration * 0.6,
            end: duration,
            text: name.to_uppercase(),
            fade: 0.6,
            ..Default::default()
        }],
        source: Some("Preset: dolly-in reveal".into()),
        ..Default::default()
    }
}

/// Move and turn every camera key by `turn` radians around Z, then by
/// `offset`: a character preset framed at the origin, re-aimed at where the
/// character stands in a map.
pub fn relocate(movie: &mut Movie, offset: Vec3, turn: f32) {
    let rot = glam::Mat3::from_rotation_z(turn);
    for c in &mut movie.cameras {
        for k in &mut c.keys {
            k.pos = (rot * Vec3::from(k.pos) + offset).to_array();
            if let Some(l) = k.look_at {
                k.look_at = Some((rot * Vec3::from(l) + offset).to_array());
            }
            if let Some(r) = k.rot.as_mut() {
                r[1] += turn.to_degrees();
            }
        }
    }
}

/// Order spawns into a short tour (nearest neighbour from the first).
fn tour(points: &[Spawn]) -> Vec<Spawn> {
    let mut left: Vec<Spawn> = points.to_vec();
    let mut out = Vec::with_capacity(left.len());
    if left.is_empty() {
        return out;
    }
    out.push(left.remove(0));
    while !left.is_empty() {
        let last = out.last().unwrap().position;
        let (i, _) = left
            .iter()
            .enumerate()
            .min_by(|a, b| {
                a.1.position
                    .distance(last)
                    .total_cmp(&b.1.position.distance(last))
            })
            .unwrap();
        out.push(left.remove(i));
    }
    out
}

/// Seconds each flythrough shot holds before cutting to the next start.
pub const FLY_SHOT_SECONDS: f32 = 4.0;

/// Tour the map's player starts: one short push-in shot per start, facing
/// the way the start faces (into the play area), with a cut between shots
/// so the camera never flies through walls. Without starts it circles the
/// whole level from above.
pub fn flythrough(map: &Path, spawns: &[Spawn], bounds: Option<(Vec3, Vec3)>, speed: f32) -> Movie {
    let speed = speed.max(50.0);
    let name = map
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Map".into());
    let mut keys = Vec::new();
    // Spread the starts out: drop ones closer than 300 units to a kept one.
    let mut picked: Vec<Spawn> = Vec::new();
    for s in spawns {
        if picked
            .iter()
            .all(|q| q.position.distance(s.position) > 300.0)
        {
            picked.push(*s);
        }
        if picked.len() >= 8 {
            break;
        }
    }
    let path = tour(&picked);
    if !path.is_empty() {
        // Push in a little, never more than about two player widths.
        let push = (speed * FLY_SHOT_SECONDS * 0.25).min(160.0);
        for (i, s) in path.iter().enumerate() {
            let fwd = Vec3::new(s.yaw.cos(), s.yaw.sin(), 0.0);
            let base = s.position + Vec3::Z * 70.0;
            let t0 = i as f32 * FLY_SHOT_SECONDS;
            for (dt, along, cut) in [(0.0, -0.5, i > 0), (FLY_SHOT_SECONDS, 0.5, false)] {
                let eye = base + fwd * push * along;
                keys.push(CameraKey {
                    t: t0 + dt,
                    pos: eye.to_array(),
                    look_at: Some((eye + fwd * 600.0 - Vec3::Z * 60.0).to_array()),
                    fov: Some(90.0),
                    cut,
                    ..Default::default()
                });
            }
        }
    } else {
        let (lo, hi) = bounds.unwrap_or((Vec3::splat(-2000.0), Vec3::splat(2000.0)));
        let center = (lo + hi) * 0.5;
        let radius = ((hi - lo).truncate().length() * 0.6).max(500.0);
        let duration = (std::f32::consts::TAU * radius / speed).clamp(8.0, 40.0);
        for i in 0..=12 {
            let u = i as f32 / 12.0;
            let a = u * std::f32::consts::TAU;
            let eye = center + Vec3::new(a.cos() * radius, a.sin() * radius, (hi.z - lo.z) * 0.6);
            keys.push(CameraKey {
                t: duration * u,
                pos: eye.to_array(),
                look_at: Some(center.to_array()),
                fov: Some(80.0),
                ..Default::default()
            });
        }
    }
    let duration = keys.last().map_or(10.0, |k| k.t).max(1.0);
    Movie {
        title: format!("{name} flythrough"),
        fps: 30.0,
        supersample: 1,
        duration: Some(duration),
        map: Some(map.to_path_buf()),
        cameras: vec![CameraTrack {
            id: "fly".into(),
            interp: Interp::Smooth,
            keys,
        }],
        fade: fade_in_out(duration),
        titles: vec![Title {
            start: 0.5,
            end: (duration * 0.4).max(2.5),
            text: name,
            ..Default::default()
        }],
        source: Some("Preset: map flythrough".into()),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orbit_circles_at_constant_distance_and_looks_at_the_subject() {
        let m = orbit(Path::new("a.ukx"), Some("Hero"), None, 180.0, 8.0, 1.0);
        let center = Vec3::new(0.0, 0.0, 180.0 * 0.52);
        let d0 = m.camera_at(0.0).unwrap().eye.truncate().length();
        for t in [1.0, 2.5, 4.0, 7.9] {
            let s = m.camera_at(t).unwrap();
            let d = s.eye.truncate().length();
            assert!(
                (d - d0).abs() / d0 < 0.02,
                "radius drift at {t}: {d} vs {d0}"
            );
            assert!(s.forward().dot((center - s.eye).normalize()) > 0.999);
        }
        assert_eq!(m.duration(), 8.0);
    }

    #[test]
    fn dolly_ends_closer_than_it_starts() {
        let m = dolly(Path::new("a.ukx"), None, None, 180.0, 6.0);
        let head = Vec3::new(0.0, 0.0, 162.0);
        let a = m.camera_at(0.0).unwrap().eye.distance(head);
        let b = m.camera_at(6.0).unwrap().eye.distance(head);
        assert!(b < a * 0.6, "{a} -> {b}");
    }

    #[test]
    fn flythrough_visits_spread_out_starts_in_a_short_tour() {
        let spawns: Vec<Spawn> = [0.0, 1000.0, 1010.0, 3000.0, 2000.0]
            .iter()
            .map(|&x| Spawn {
                position: Vec3::new(x, 0.0, 0.0),
                yaw: 0.0,
            })
            .collect();
        let m = flythrough(Path::new("DM-X.ut2"), &spawns, None, 500.0);
        let keys = &m.cameras[0].keys;
        // Two keys per start, in tour order, pushing forward along +X.
        let xs: Vec<f32> = keys.iter().step_by(2).map(|k| k.pos[0].round()).collect();
        assert_eq!(xs, vec![-80.0, 920.0, 1920.0, 2920.0]);
        assert!(keys[1].pos[0] > keys[0].pos[0]);
        // Every new start begins with a cut, so no flying through walls.
        let cuts: Vec<bool> = keys.iter().map(|k| k.cut).collect();
        assert_eq!(
            cuts,
            vec![false, false, true, false, true, false, true, false]
        );
        assert!((m.duration() - 4.0 * FLY_SHOT_SECONDS).abs() < 1e-3);
        let none = flythrough(
            Path::new("DM-X.ut2"),
            &[],
            Some((Vec3::splat(-1000.0), Vec3::splat(1000.0))),
            500.0,
        );
        assert_eq!(none.cameras[0].keys.len(), 13);
    }
}
