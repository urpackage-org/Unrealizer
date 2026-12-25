// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Play a UE2 Matinee scene the way the engine's `ASceneManager` does and
//! bake it into a [`Movie`]: camera keys at a fixed rate (with cut keys where
//! the scene jumps), Unreal FOV, and the fade track.
//!
//! Engine behaviour reproduced (UE2 `ASceneManager::Tick` and the
//! `MatSubAction` updates):
//! - Actions run back to back; action `i` moves from action `i-1`'s point to
//!   its own, in a straight line or a cubic Bezier through
//!   `prev + StartControlPoint` and `point + EndControlPoint`.
//!   `bConstantPathVelocity` sets the duration from the path length.
//! - Scene time advances by `dt * GameSpeed * SceneSpeed`; both are set by
//!   sub actions that blend from `Min` (0 = current value) to `Max`, and keep
//!   their last value after ending. FOV and fades work the same way.
//! - An orientation sub action switches the camera mode (none, look at an
//!   actor, face the path, interpolate between point rotations) and eases
//!   from the rotation at the switch over `EaseInTime`.
//! - Camera shake adds a random rotation each frame while it runs.
//!
//! One deliberate change: the first action stays on its own point instead of
//! sweeping in from the last action's point (the engine teleports the camera
//! there at scene start anyway).

use std::path::Path;

use glam::Vec3;
use unrealizer_core::assets::matinee::{
    ActionKind, CamOrientation, MatineeScene, PathStyle, SubActionKind,
};

use super::{rot_units_to_deg, CameraKey, CameraTrack, FadeKey, Interp, Movie};

/// Default rate for baked camera keys (keys per second of output).
pub const BAKE_RATE: f32 = 30.0;

/// Unreal's default player FOV.
const DEFAULT_FOV: f32 = 90.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Waiting,
    Running,
    Ending,
    Expired,
}

struct Leg {
    from: Vec3,
    to: Vec3,
    ctrl: Option<(Vec3, Vec3)>,
    start: f32,
    duration: f32,
    /// Rotations (units) of the previous and this action's point.
    rot_from: [f32; 3],
    rot_to: [f32; 3],
}

impl Leg {
    fn at(&self, u: f32) -> Vec3 {
        let u = u.clamp(0.0, 1.0);
        match self.ctrl {
            None => self.from.lerp(self.to, u),
            Some((c1, c2)) => {
                let v = 1.0 - u;
                self.from * (v * v * v)
                    + c1 * (3.0 * v * v * u)
                    + c2 * (3.0 * v * u * u)
                    + self.to * (u * u * u)
            }
        }
    }

    fn tangent(&self, u: f32) -> Vec3 {
        let u = u.clamp(0.0, 1.0);
        match self.ctrl {
            None => self.to - self.from,
            Some((c1, c2)) => {
                let v = 1.0 - u;
                (c1 - self.from) * (3.0 * v * v)
                    + (c2 - c1) * (6.0 * v * u)
                    + (self.to - c2) * (3.0 * u * u)
            }
        }
    }

    fn length(&self) -> f32 {
        let mut len = 0.0;
        let mut prev = self.at(0.0);
        for i in 1..=100 {
            let p = self.at(i as f32 / 100.0);
            len += p.distance(prev);
            prev = p;
        }
        len
    }
}

struct Sub {
    start: f32,
    end: f32,
    kind: SubActionKind,
    status: Status,
    /// `Min` captured when 0 meant "current value".
    min: Option<f32>,
}

/// Small deterministic generator for camera shake.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 40) as f32) / ((1u64 << 24) as f32)
    }
    fn range(&mut self, r: [f32; 2]) -> f32 {
        r[0] + (r[1] - r[0]) * self.next()
    }
}

fn rotation_to(dir: Vec3) -> Option<[f32; 3]> {
    if dir.length_squared() < 1e-8 {
        return None;
    }
    let d = dir.normalize();
    let k = 65536.0 / std::f32::consts::TAU;
    Some([d.z.asin() * k, d.y.atan2(d.x) * k, 0.0])
}

/// Signed shortest difference in rotator units.
fn short_delta(d: f32) -> f32 {
    (d + 32768.0).rem_euclid(65536.0) - 32768.0
}

fn smooth(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Camera mode before the first orientation sub action. The engine leaves
/// it to an uninitialised struct; stock UT2004 flybys (CTF-Face3,
/// DM-Inferno) aim each interpolation point at the next stretch and add no
/// orientation sub action, so interpolating between point rotations is what
/// their authors set up.
pub const DEFAULT_ORIENTATION: CamOrientation = CamOrientation::Interpolate;

/// Bake `scene` from `map` into a movie with camera keys every
/// `1 / rate` seconds of output.
pub fn bake(scene: &MatineeScene, map: &Path, rate: f32) -> Movie {
    bake_with(scene, map, rate, DEFAULT_ORIENTATION)
}

/// [`bake`] with the camera mode used until the first orientation sub action.
pub fn bake_with(
    scene: &MatineeScene,
    map: &Path,
    rate: f32,
    default_mode: CamOrientation,
) -> Movie {
    let rate = rate.clamp(5.0, 240.0);
    let actions = &scene.actions;

    // Points, falling back to the previous action's when one is missing.
    let mut points: Vec<(Vec3, [f32; 3])> = Vec::with_capacity(actions.len());
    for a in actions {
        let p = a
            .point
            .as_ref()
            .map(|p| (Vec3::from(p.location), p.rotation.map(|r| r as f32)))
            .or_else(|| points.last().copied())
            .unwrap_or((Vec3::ZERO, [0.0; 3]));
        points.push(p);
    }

    let mut legs = Vec::with_capacity(actions.len());
    let mut clock = 0.0;
    for (i, a) in actions.iter().enumerate() {
        let prev = i.saturating_sub(1);
        let (from, rot_from) = points[prev];
        let (to, rot_to) = points[i];
        let ctrl = (i > 0 && a.kind == ActionKind::MoveCamera && a.path_style == PathStyle::Bezier)
            .then(|| {
                (
                    from + Vec3::from(actions[prev].start_control),
                    to + Vec3::from(a.end_control),
                )
            });
        let mut leg = Leg {
            from,
            to,
            ctrl,
            start: clock,
            duration: a.duration.max(0.0),
            rot_from,
            rot_to,
        };
        if a.constant_velocity && a.path_velocity > 0.0 {
            leg.duration = leg.length() / a.path_velocity;
        }
        clock += leg.duration;
        legs.push(leg);
    }
    let total = clock;

    let mut subs: Vec<Sub> = Vec::new();
    for (i, a) in actions.iter().enumerate() {
        for s in &a.sub_actions {
            let start = legs[i].start + s.delay.max(0.0);
            subs.push(Sub {
                start,
                end: start + s.duration.max(0.0),
                kind: s.kind.clone(),
                status: Status::Waiting,
                min: None,
            });
        }
    }

    let mut movie = Movie {
        title: format!(
            "{} · {}",
            map.file_stem()
                .map(|s| s.to_string_lossy())
                .unwrap_or_default(),
            scene.tag.as_deref().unwrap_or(&scene.name)
        ),
        map: Some(map.to_path_buf()),
        source: Some(format!(
            "Matinee scene {} (tag {}) in {}",
            scene.name,
            scene.tag.as_deref().unwrap_or("-"),
            map.display()
        )),
        ..Default::default()
    };
    let Some(&(start_pos, start_rot)) = points.first() else {
        return movie;
    };

    // Engine state.
    let mut scene_speed = 1.0f32;
    let mut game_speed = 1.0f32;
    let mut fov = DEFAULT_FOV;
    let mut fade_scale = 1.0f32; // 1 = clear
    let mut fade_color = [0.0f32; 3];
    let mut mode = default_mode;
    let mut look_at: Option<Vec3> = None;
    let mut ease_in = 0.0f32;
    let mut reverse = [false; 3];
    let mut start_rotation = start_rot;
    let mut ease_elapsed = f32::MAX;
    let mut rotation = start_rot;
    let mut rng = Rng(0x5eed_1234_abcd);

    let current_leg = |s: f32| -> usize {
        let live = legs
            .iter()
            .rposition(|l| l.duration > 0.0 && l.start <= s)
            .unwrap_or(0);
        live
    };

    let dt = 1.0 / rate;
    let mut s = 0.0f32;
    let mut out_t = 0.0f32;
    let mut keys: Vec<CameraKey> = Vec::new();
    let mut fades: Vec<FadeKey> = Vec::new();
    let mut last_leg: Option<usize> = None;
    let mut last_pos = start_pos;
    loop {
        let ending = s > total;
        let s_eval = s.min(total);
        let li = current_leg(s_eval);
        let leg = &legs[li];
        let u = if leg.duration > 0.0 {
            (s_eval - leg.start) / leg.duration
        } else {
            1.0
        };
        let pos = if li == 0 { leg.to } else { leg.at(u) };

        // Sub actions, in list order like the engine.
        let mut shake = [0.0f32; 3];
        for sub in subs.iter_mut() {
            if sub.status == Status::Expired {
                continue;
            }
            if sub.status == Status::Ending {
                sub.status = Status::Expired;
                continue;
            }
            let begins = if sub.start <= 0.0 {
                s_eval >= 0.0
            } else {
                s > sub.start
            };
            if sub.status == Status::Waiting && begins {
                sub.status = Status::Running;
            } else if sub.status == Status::Running && s > sub.end {
                sub.status = Status::Ending;
            }
            if sub.status == Status::Waiting {
                continue;
            }
            let pct = if sub.status == Status::Ending || sub.end <= sub.start {
                1.0
            } else {
                ((s - sub.start) / (sub.end - sub.start)).clamp(0.0, 1.0)
            };
            let blend = |min: f32, max: f32, current: f32, captured: &mut Option<f32>| {
                let lo = if min == 0.0 {
                    *captured.get_or_insert(current)
                } else {
                    min
                };
                lo + pct * (max - lo)
            };
            match &sub.kind {
                SubActionKind::Fov { min, max } => fov = blend(*min, *max, fov, &mut sub.min),
                SubActionKind::GameSpeed { min, max } => {
                    game_speed = blend(*min, *max, game_speed, &mut sub.min)
                }
                SubActionKind::SceneSpeed { min, max } => {
                    scene_speed = blend(*min, *max, scene_speed, &mut sub.min)
                }
                SubActionKind::Fade { color, fade_out } => {
                    fade_color = [color[0], color[1], color[2]].map(|c| c as f32 / 255.0);
                    fade_scale = if *fade_out { 1.0 - pct } else { pct };
                }
                SubActionKind::Orientation {
                    mode: m,
                    look_at: target,
                    ease_in: e,
                    reverse: r,
                } => {
                    mode = *m;
                    look_at = target.as_ref().map(|p| Vec3::from(p.location));
                    ease_in = *e;
                    reverse = *r;
                    start_rotation = rotation;
                    ease_elapsed = 0.0;
                    sub.status = Status::Expired;
                }
                SubActionKind::Shake { pitch, yaw, roll } => {
                    if sub.status == Status::Running {
                        shake[0] += rng.range(*pitch);
                        shake[1] += rng.range(*yaw);
                        shake[2] += rng.range(*roll);
                    }
                }
                SubActionKind::Other => {}
            }
        }

        // Rotation for the current mode, eased from the switch.
        let desired = match mode {
            CamOrientation::LookAtActor => look_at.and_then(|t| rotation_to(t - pos)),
            CamOrientation::FacePath => rotation_to(leg.tangent(u)),
            CamOrientation::Interpolate => Some([0, 1, 2].map(|i| {
                // Only wrap past half a turn, so other legs bake as before.
                let mut d = leg.rot_to[i] - leg.rot_from[i];
                if d.abs() > 32768.0 {
                    d = short_delta(d);
                }
                leg.rot_from[i] + d * u.clamp(0.0, 1.0)
            })),
            CamOrientation::None | CamOrientation::Dolly => None,
        }
        .unwrap_or(rotation);
        let interp = if ease_in > 0.0 {
            smooth(ease_elapsed / ease_in)
        } else {
            1.0
        };
        let mut next = [0.0; 3];
        for i in 0..3 {
            let mut d = short_delta(desired[i] - start_rotation[i]);
            if reverse[i] {
                d += if d < 0.0 { 65535.0 } else { -65535.0 };
            }
            next[i] = start_rotation[i] + d * interp;
        }
        rotation = next;
        let shown = [0, 1, 2].map(|i| rotation[i] + shake[i]);

        let cut = last_leg.is_some_and(|l| l != li) && pos.distance(last_pos) > 64.0;
        keys.push(CameraKey {
            t: (out_t * 1000.0).round() / 1000.0,
            pos: pos.to_array().map(|v| (v * 100.0).round() / 100.0),
            rot: Some(shown.map(|r| (rot_units_to_deg(r) * 1000.0).round() / 1000.0)),
            fov: Some((fov * 100.0).round() / 100.0),
            cut,
            ..Default::default()
        });
        fades.push(FadeKey {
            t: (out_t * 1000.0).round() / 1000.0,
            amount: 1.0 - fade_scale.clamp(0.0, 1.0),
            color: fade_color,
        });
        last_leg = Some(li);
        last_pos = pos;

        if ending || keys.len() > 200_000 {
            break;
        }
        let game_dt = dt * game_speed.max(0.0);
        s += game_dt * scene_speed.max(0.0);
        ease_elapsed += game_dt;
        out_t += dt;
        if game_speed <= 0.0 || scene_speed <= 0.0 {
            // A frozen scene would never end; stop after a minute of it.
            if out_t > total + 60.0 {
                break;
            }
        }
    }

    movie.cameras = vec![CameraTrack {
        id: "matinee".into(),
        interp: Interp::Smooth,
        keys,
    }];
    movie.fade = simplify_fades(fades);
    movie.duration = Some(out_t);
    movie
}

/// Drop fade keys that a straight line through their neighbours already gives.
fn simplify_fades(keys: Vec<FadeKey>) -> Vec<FadeKey> {
    if keys.iter().all(|k| k.amount <= 1e-4) {
        return Vec::new();
    }
    let mut out: Vec<FadeKey> = Vec::new();
    for i in 0..keys.len() {
        if i == 0 || i + 1 == keys.len() {
            out.push(keys[i]);
            continue;
        }
        let (a, b, c) = (keys[i - 1], keys[i], keys[i + 1]);
        let u = if c.t > a.t {
            (b.t - a.t) / (c.t - a.t)
        } else {
            0.5
        };
        let predicted = a.amount + (c.amount - a.amount) * u;
        if (b.amount - predicted).abs() > 1e-3 || b.color != a.color || b.color != c.color {
            out.push(b);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use unrealizer_core::assets::matinee::{InterpPoint, MatAction, SubAction};

    fn point(name: &str, loc: [f32; 3], yaw: i32) -> Option<InterpPoint> {
        Some(InterpPoint {
            name: name.into(),
            location: loc,
            rotation: [0, yaw, 0],
        })
    }

    fn action(kind: ActionKind, p: Option<InterpPoint>, duration: f32) -> MatAction {
        MatAction {
            name: "A".into(),
            class: "ActionMoveCamera".into(),
            kind,
            path_style: PathStyle::Linear,
            point: p,
            duration,
            comment: None,
            start_control: [0.0; 3],
            end_control: [0.0; 3],
            constant_velocity: false,
            path_velocity: 0.0,
            sub_actions: Vec::new(),
        }
    }

    fn scene(actions: Vec<MatAction>) -> MatineeScene {
        MatineeScene {
            name: "SceneManager0".into(),
            tag: Some("Intro".into()),
            affects_actor: false,
            affected_actor: None,
            looping: false,
            cinematic_view: true,
            next_scene_tag: None,
            actions,
        }
    }

    #[test]
    fn camera_moves_point_to_point_in_the_action_durations() {
        let s = scene(vec![
            action(ActionKind::MoveCamera, point("P0", [0.0, 0.0, 0.0], 0), 0.0),
            action(
                ActionKind::MoveCamera,
                point("P1", [300.0, 0.0, 0.0], 0),
                3.0,
            ),
            action(ActionKind::Pause, point("P1", [300.0, 0.0, 0.0], 0), 1.0),
        ]);
        let m = bake(&s, Path::new("AS-Test.ut2"), 30.0);
        assert!((m.duration() - 4.0).abs() < 0.05, "{}", m.duration());
        let mid = m.camera_at(1.5).unwrap();
        assert!((mid.eye.x - 150.0).abs() < 2.0, "{}", mid.eye.x);
        assert!((m.camera_at(3.5).unwrap().eye.x - 300.0).abs() < 1e-3);
        assert!(!m.cameras[0].keys.iter().any(|k| k.cut));
    }

    #[test]
    fn zero_length_jump_becomes_a_cut_key() {
        let s = scene(vec![
            action(ActionKind::MoveCamera, point("P0", [0.0; 3], 0), 0.0),
            action(ActionKind::Pause, point("P0", [0.0; 3], 0), 1.0),
            action(
                ActionKind::MoveCamera,
                point("P1", [5000.0, 0.0, 0.0], 0),
                0.0,
            ),
            action(ActionKind::Pause, point("P1", [5000.0, 0.0, 0.0], 0), 1.0),
        ]);
        let m = bake(&s, Path::new("X.ut2"), 30.0);
        let keys = &m.cameras[0].keys;
        let cut = keys.iter().position(|k| k.cut).expect("a cut key");
        assert!((keys[cut].t - 1.0).abs() < 0.05);
        assert_eq!(keys[cut].pos[0], 5000.0);
        assert_eq!(keys[cut - 1].pos[0], 0.0);
    }

    #[test]
    fn look_at_fov_fade_and_game_speed_follow_their_sub_actions() {
        let mut a = action(ActionKind::Pause, point("P0", [0.0; 3], 0), 2.0);
        a.sub_actions = vec![
            SubAction {
                name: "O".into(),
                class: "SubActionOrientation".into(),
                delay: 0.0,
                duration: 0.0,
                kind: SubActionKind::Orientation {
                    mode: CamOrientation::LookAtActor,
                    look_at: point("T", [0.0, 100.0, 0.0], 0),
                    ease_in: 0.0,
                    reverse: [false; 3],
                },
            },
            SubAction {
                name: "F".into(),
                class: "SubActionFOV".into(),
                delay: 0.0,
                duration: 1.0,
                kind: SubActionKind::Fov {
                    min: 90.0,
                    max: 40.0,
                },
            },
            SubAction {
                name: "Fade".into(),
                class: "SubActionFade".into(),
                delay: 0.0,
                duration: 1.0,
                kind: SubActionKind::Fade {
                    color: [0, 0, 0, 255],
                    fade_out: false,
                },
            },
            SubAction {
                name: "Slow".into(),
                class: "SubActionGameSpeed".into(),
                delay: 1.0,
                duration: 0.0,
                kind: SubActionKind::GameSpeed { min: 0.5, max: 0.5 },
            },
        ];
        let s = scene(vec![
            action(ActionKind::MoveCamera, point("P0", [0.0; 3], 0), 0.0),
            a,
        ]);
        let m = bake(&s, Path::new("X.ut2"), 60.0);
        let late = m.camera_at(1.0).unwrap();
        assert!(
            (late.yaw.rem_euclid(360.0) - 90.0).abs() < 0.5,
            "{}",
            late.yaw
        );
        let fov_end = m.cameras[0]
            .keys
            .iter()
            .find(|k| k.t >= 1.05)
            .unwrap()
            .fov
            .unwrap();
        assert!((fov_end - 40.0).abs() < 0.5, "{fov_end}");
        // Fades in from black over the first second.
        assert!(m.fade_at(0.0).0 > 0.95);
        assert!(m.fade_at(1.2).0 < 0.05);
        // Half speed after 1 s: the 2 s scene takes about 3 s.
        assert!((m.duration() - 3.0).abs() < 0.1, "{}", m.duration());
    }

    #[test]
    fn bezier_legs_pass_near_their_handles_and_end_on_the_point() {
        let mut first = action(ActionKind::MoveCamera, point("P0", [0.0; 3], 0), 0.0);
        first.start_control = [0.0, 400.0, 0.0];
        let mut second = action(
            ActionKind::MoveCamera,
            point("P1", [400.0, 0.0, 0.0], 0),
            2.0,
        );
        second.path_style = PathStyle::Bezier;
        second.end_control = [0.0, 400.0, 0.0];
        let m = bake(&scene(vec![first, second]), Path::new("X.ut2"), 30.0);
        let mid = m.camera_at(1.0).unwrap().eye;
        assert!(mid.y > 250.0, "curve bows towards the handles: {mid}");
        let end = m.camera_at(2.0).unwrap().eye;
        assert!(end.distance(Vec3::new(400.0, 0.0, 0.0)) < 1.0);
    }

    #[test]
    fn wrapped_pitch_takes_the_short_path() {
        let tilt = |pitch, duration| {
            let mut p = point("P", [0.0; 3], 0).unwrap();
            p.rotation[0] = pitch;
            action(ActionKind::MoveCamera, Some(p), duration)
        };
        let s = scene(vec![tilt(64512, 0.0), tilt(1024, 2.0)]);
        let m = bake(&s, Path::new("Test.ut2"), 8.0);
        assert!(m.camera_at(1.0).unwrap().pitch.abs() < 0.01);
        assert!((0..=16).all(|i| m.camera_at(i as f32 / 8.0).unwrap().pitch.abs() < 6.0));
    }
}
