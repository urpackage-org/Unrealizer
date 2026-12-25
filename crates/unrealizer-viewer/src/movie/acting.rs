// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Acting: where each actor is, which way it faces and which animations
//! play at any moment, from its moves, fire bursts and clips.
//!
//! Animations stack like UT2004's channels: the idle at the bottom, walking
//! or running blended in while the actor moves, upper-body firing on top,
//! then the actor's own clips (gestures, hits, deaths). Every change blends
//! over a fraction of a second instead of snapping.

use glam::Vec3;

use super::{Actor, AnimClip, Movie};

/// Seconds to blend a layer in or out.
pub const BLEND: f32 = 0.2;
/// Degrees per second an actor turns.
const TURN_RATE: f32 = 540.0;
/// Yaw table resolution.
const YAW_HZ: f32 = 60.0;

/// One straight walk or run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Segment {
    pub t0: f32,
    pub t1: f32,
    pub from: Vec3,
    pub to: Vec3,
    pub gait: super::Gait,
    /// Animation speed (1 = the gait's normal speed).
    pub rate: f32,
}

impl Segment {
    fn yaw(&self) -> Option<f32> {
        let d = self.to - self.from;
        (d.truncate().length_squared() > 1.0).then(|| d.y.atan2(d.x))
    }
}

/// An animation to mix in, by name.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerPick {
    pub anim: String,
    pub time: f32,
    pub weight: f32,
    /// Upper body only.
    pub upper: bool,
    /// Play it looping (`time` is then wrapped by the caller) or clamped.
    pub looping: bool,
}

/// One actor at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct ActorState {
    /// Feet, Unreal units (Z from the path; snap to the floor separately).
    pub pos: Vec3,
    /// Facing, radians (0 = +X).
    pub yaw: f32,
    pub moving: bool,
    pub layers: Vec<LayerPick>,
}

/// A shot fired: who, when, which burst.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shot {
    pub t: f32,
    pub actor: usize,
    pub fire: usize,
    /// Index of the shot in its burst (for scatter).
    pub n: usize,
}

/// Every actor's resolved path and facing for a movie.
#[derive(Debug, Clone)]
pub struct Blocking {
    paths: Vec<Vec<Segment>>,
    starts: Vec<(Vec3, f32)>,
    yaw_tables: Vec<Vec<f32>>,
    duration: f32,
}

fn ramp(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

fn wrap_pi(a: f32) -> f32 {
    (a + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
}

fn resolve_paths(
    movie: &Movie,
    starts: &[(Vec3, f32)],
    others: Option<&[Vec<Segment>]>,
) -> Vec<Vec<Segment>> {
    movie
        .actors
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let mut segs = Vec::new();
            let mut here = starts[i].0;
            let mut free_at = 0.0f32;
            for m in &a.moves {
                let target = if let Some(id) = &m.to_actor {
                    let Some(others) = others else { continue };
                    let Some(j) = movie.actors.iter().position(|o| &o.id == id) else {
                        continue;
                    };
                    let t = m.start.max(free_at);
                    let there = position_on(&others[j], starts[j].0, t);
                    let d = there - here;
                    let flat = Vec3::new(d.x, d.y, 0.0);
                    let len = flat.length();
                    if len <= m.stop_short {
                        continue;
                    }
                    here + flat * ((len - m.stop_short) / len) + Vec3::Z * d.z
                } else if let Some(to) = m.to {
                    starts[i].0 + Vec3::from(to)
                } else {
                    continue;
                };
                let base = m.gait.speed();
                let speed = m.speed.unwrap_or(base).max(1.0);
                let dist = (target - here).length();
                if dist < 1.0 {
                    continue;
                }
                let t0 = m.start.max(free_at);
                let t1 = t0 + dist / speed;
                segs.push(Segment {
                    t0,
                    t1,
                    from: here,
                    to: target,
                    gait: m.gait,
                    rate: speed / base,
                });
                here = target;
                free_at = t1;
            }
            segs
        })
        .collect()
}

fn position_on(segs: &[Segment], start: Vec3, t: f32) -> Vec3 {
    let mut pos = start;
    for s in segs {
        if t < s.t0 {
            break;
        }
        if t <= s.t1 {
            let u = (t - s.t0) / (s.t1 - s.t0).max(1e-4);
            return s.from.lerp(s.to, u);
        }
        pos = s.to;
    }
    pos
}

impl Blocking {
    /// `starts`: each actor's feet and facing (radians) before it moves.
    pub fn new(movie: &Movie, starts: &[(Vec3, f32)]) -> Self {
        let starts = starts.to_vec();
        let first = resolve_paths(movie, &starts, None);
        let paths = resolve_paths(movie, &starts, Some(&first));
        let mut duration = movie.duration();
        for p in &paths {
            if let Some(s) = p.last() {
                duration = duration.max(s.t1);
            }
        }
        let mut b = Blocking {
            paths,
            starts,
            yaw_tables: Vec::new(),
            duration,
        };
        b.yaw_tables = (0..movie.actors.len())
            .map(|i| b.yaw_table(movie, i))
            .collect();
        b
    }

    pub fn segments(&self, actor: usize) -> &[Segment] {
        self.paths.get(actor).map_or(&[], |p| p.as_slice())
    }

    pub fn position(&self, actor: usize, t: f32) -> Vec3 {
        position_on(self.segments(actor), self.starts[actor].0, t)
    }

    fn moving_segment(&self, actor: usize, t: f32) -> Option<&Segment> {
        self.segments(actor).iter().find(|s| t >= s.t0 && t <= s.t1)
    }

    /// Where an actor wants to face at `t` (radians), if anywhere.
    fn desired_yaw(&self, movie: &Movie, actor: usize, t: f32) -> Option<f32> {
        let a = &movie.actors[actor];
        let here = self.position(actor, t);
        let toward = |id: &str| -> Option<f32> {
            let j = movie.actors.iter().position(|o| o.id == id)?;
            let d = self.position(j, t) - here;
            (d.truncate().length_squared() > 1.0).then(|| d.y.atan2(d.x))
        };
        if let Some(s) = self.moving_segment(actor, t) {
            return s.yaw();
        }
        for f in &a.fire {
            if t >= f.start - 0.3 && t <= f.start + f.duration + 0.3 {
                if let Some(id) = &f.target {
                    if let Some(y) = toward(id) {
                        return Some(y);
                    }
                }
                if let Some(at) = f.at {
                    let d = Vec3::from(at) - here;
                    if d.truncate().length_squared() > 1.0 {
                        return Some(d.y.atan2(d.x));
                    }
                }
            }
        }
        if let Some(id) = &a.face {
            if let Some(y) = toward(id) {
                return Some(y);
            }
        }
        // Keep facing the way the last move went.
        self.segments(actor)
            .iter()
            .rev()
            .find(|s| s.t1 <= t)
            .and_then(Segment::yaw)
    }

    fn yaw_table(&self, movie: &Movie, actor: usize) -> Vec<f32> {
        let n = (self.duration.min(36_000.0) * YAW_HZ).ceil() as usize + 2;
        let step = TURN_RATE.to_radians() / YAW_HZ;
        let mut yaw = self
            .desired_yaw(movie, actor, 0.0)
            .unwrap_or(self.starts[actor].1);
        let mut out = Vec::with_capacity(n);
        for k in 0..n {
            let t = k as f32 / YAW_HZ;
            if let Some(want) = self.desired_yaw(movie, actor, t) {
                let d = wrap_pi(want - yaw);
                yaw += d.clamp(-step, step);
            }
            out.push(yaw);
        }
        out
    }

    pub fn yaw(&self, actor: usize, t: f32) -> f32 {
        let table = &self.yaw_tables[actor];
        if table.is_empty() {
            return self.starts[actor].1;
        }
        let x = (t.max(0.0) * YAW_HZ).min((table.len() - 1) as f32);
        let i = x.floor() as usize;
        let j = (i + 1).min(table.len() - 1);
        let u = x - i as f32;
        table[i] + wrap_pi(table[j] - table[i]) * u
    }

    /// Everything about one actor at `t`. `anim_len` gives an animation's
    /// length in seconds (`None`: the mesh does not have it).
    pub fn state(
        &self,
        movie: &Movie,
        actor: usize,
        t: f32,
        anim_len: &dyn Fn(&str) -> Option<f32>,
    ) -> ActorState {
        let a = &movie.actors[actor];
        let pos = self.position(actor, t);
        let yaw = self.yaw(actor, t);
        let mut layers = Vec::new();

        // Idle at the bottom.
        let idle = idle_anim(a, anim_len);
        if let Some(idle) = idle {
            layers.push(LayerPick {
                anim: idle,
                time: t,
                weight: 1.0,
                upper: false,
                looping: true,
            });
        }

        // Walking / running, blended at both ends of each leg.
        let mut moving = false;
        for s in self.segments(actor) {
            if t < s.t0 - BLEND || t > s.t1 + BLEND {
                continue;
            }
            let w = ramp((t - s.t0) / BLEND + 0.5).min(ramp((s.t1 - t) / BLEND + 0.5));
            if w <= 0.0 {
                continue;
            }
            moving |= t >= s.t0 && t <= s.t1;
            let name = pick(anim_len, &[s.gait.anim(), "RunF"]);
            if let Some(name) = name {
                layers.push(LayerPick {
                    anim: name,
                    time: (t - s.t0).max(0.0) * s.rate,
                    weight: w,
                    upper: false,
                    looping: true,
                });
            }
        }

        // Upper-body firing.
        let big = a.weapon.as_ref().is_some_and(|w| w.is_biggun());
        let burst = if big {
            ["Biggun_Burst", "Rifle_Burst"]
        } else {
            ["Rifle_Burst", "Biggun_Burst"]
        };
        for f in &a.fire {
            let (s, e) = (f.start, f.start + f.duration);
            if t < s - 0.1 || t > e + 0.25 {
                continue;
            }
            let w = ramp((t - (s - 0.1)) / 0.1).min(ramp((e + 0.25 - t) / 0.25));
            if let Some(name) = pick(anim_len, &burst) {
                layers.push(LayerPick {
                    anim: name,
                    time: (t - s).max(0.0),
                    weight: w,
                    upper: true,
                    looping: true,
                });
            }
        }

        // The actor's own clips on top.
        for (i, c) in a.anims.iter().enumerate() {
            let Some(len) = anim_len(&c.name) else {
                continue;
            };
            let end = clip_end(a, i, len);
            if t < c.start || t >= end {
                continue;
            }
            let fade_in = if c.start <= 0.0 {
                1.0
            } else {
                ramp((t - c.start) / 0.15)
            };
            let fade_out = if end.is_finite() {
                ramp((end - t) / 0.15)
            } else {
                1.0
            };
            layers.push(LayerPick {
                anim: c.name.clone(),
                time: c.local_time(t, len),
                weight: fade_in.min(fade_out),
                upper: c.upper,
                looping: c.effective_looping(),
            });
        }

        ActorState {
            pos,
            yaw,
            moving,
            layers,
        }
    }

    /// Every shot of every burst, in time order.
    pub fn shots(movie: &Movie) -> Vec<Shot> {
        let mut out = Vec::new();
        for (ai, a) in movie.actors.iter().enumerate() {
            for (fi, f) in a.fire.iter().enumerate() {
                for (n, t) in f.shots().into_iter().enumerate() {
                    out.push(Shot {
                        t,
                        actor: ai,
                        fire: fi,
                        n,
                    });
                }
            }
        }
        out.sort_by(|a, b| a.t.total_cmp(&b.t));
        out
    }

    /// Footstep times per actor: two steps per walk/run cycle.
    pub fn footsteps(
        &self,
        movie: &Movie,
        anim_len: &dyn Fn(usize, &str) -> Option<f32>,
    ) -> Vec<(f32, usize)> {
        let mut out = Vec::new();
        for (i, a) in movie.actors.iter().enumerate() {
            if !a.footsteps {
                continue;
            }
            for s in self.segments(i) {
                let cycle = anim_len(i, s.gait.anim()).unwrap_or(0.7) / s.rate.max(0.1);
                let half = (cycle * 0.5).max(0.15);
                let mut t = s.t0 + half * 0.5;
                while t < s.t1 {
                    out.push((t, i));
                    t += half;
                }
            }
        }
        out.sort_by(|a, b| a.0.total_cmp(&b.0));
        out
    }
}

fn pick(anim_len: &dyn Fn(&str) -> Option<f32>, names: &[&str]) -> Option<String> {
    names
        .iter()
        .find(|n| anim_len(n).is_some())
        .map(|n| n.to_string())
}

fn idle_anim(a: &Actor, anim_len: &dyn Fn(&str) -> Option<f32>) -> Option<String> {
    if let Some(idle) = &a.idle {
        return anim_len(idle).is_some().then(|| idle.clone());
    }
    let big = a.weapon.as_ref().is_some_and(|w| w.is_biggun());
    match (&a.weapon, big) {
        (Some(_), true) => pick(anim_len, &["Idle_Biggun", "Idle_Rifle", "Idle_Rest"]),
        (Some(_), false) => pick(anim_len, &["Idle_Rifle", "Idle_Biggun", "Idle_Rest"]),
        (None, _) => pick(anim_len, &["Idle_Rest", "Idle_Rifle"]),
    }
}

/// When clip `i` stops: its `end`, the end of a one-shot (never if held),
/// or the next clip on the same body part for loops.
fn clip_end(a: &Actor, i: usize, len: f32) -> f32 {
    let c: &AnimClip = &a.anims[i];
    if let Some(e) = c.end {
        return e;
    }
    if !c.effective_looping() {
        if c.hold {
            return f32::INFINITY;
        }
        return c.start + (len - c.offset).max(0.0) / c.rate.max(0.01);
    }
    a.anims
        .iter()
        .skip(i + 1)
        .find(|n| n.upper == c.upper && n.start > c.start)
        .map_or(f32::INFINITY, |n| n.start + 0.15)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::movie::{Fire, Gait, Move};

    fn lens(name: &str) -> Option<f32> {
        match name {
            "Idle_Rest" | "Idle_Rifle" => Some(2.0),
            "RunF" => Some(0.8),
            "WalkF" => Some(1.2),
            "Rifle_Burst" => Some(0.3),
            "DeathF" => Some(1.5),
            "gesture_cheer" => Some(1.0),
            _ => None,
        }
    }

    fn duel() -> Movie {
        let mut m = Movie::default();
        let mut a = Actor {
            id: "a".into(),
            ..Default::default()
        };
        a.moves.push(Move {
            start: 1.0,
            to: Some([880.0, 0.0, 0.0]),
            gait: Gait::Run,
            ..Default::default()
        });
        a.fire.push(Fire {
            start: 4.0,
            duration: 1.0,
            target: Some("b".into()),
            ..Default::default()
        });
        let mut b = Actor {
            id: "b".into(),
            face: Some("a".into()),
            ..Default::default()
        };
        b.anims.push(AnimClip {
            start: 5.0,
            name: "DeathF".into(),
            looping: false,
            hold: true,
            ..Default::default()
        });
        m.actors = vec![a, b];
        m.duration = Some(8.0);
        m
    }

    #[test]
    fn runs_at_ut2004_speed_and_blends_the_run_in() {
        let m = duel();
        let b = Blocking::new(&m, &[(Vec3::ZERO, 0.0), (Vec3::new(2000.0, 0.0, 0.0), 0.0)]);
        let s = b.segments(0)[0];
        assert!((s.t1 - 3.0).abs() < 1e-4, "880 units at 440/s = 2 s");
        assert_eq!(b.position(0, 2.0), Vec3::new(440.0, 0.0, 0.0));
        let st = b.state(&m, 0, 2.0, &lens);
        assert!(st.moving);
        let names: Vec<&str> = st.layers.iter().map(|l| l.anim.as_str()).collect();
        assert_eq!(names, ["Idle_Rest", "RunF"]);
        // Half blended at the very start of the leg.
        let st = b.state(&m, 0, 1.0, &lens);
        assert!((st.layers[1].weight - 0.5).abs() < 1e-3);
        // Stopped later: run gone.
        let st = b.state(&m, 0, 3.5, &lens);
        assert_eq!(st.layers.len(), 1);
    }

    #[test]
    fn faces_its_target_while_firing_and_death_holds() {
        let m = duel();
        let b = Blocking::new(
            &m,
            &[(Vec3::ZERO, 0.0), (Vec3::new(2000.0, 600.0, 0.0), 0.0)],
        );
        // At 4.5 s, a stands at (880, 0) firing at b: faces up-right.
        let want = (600.0f32).atan2(2000.0 - 880.0);
        assert!(
            (b.yaw(0, 4.5) - want).abs() < 0.02,
            "{} vs {want}",
            b.yaw(0, 4.5)
        );
        let st = b.state(&m, 0, 4.5, &lens);
        assert!(st.layers.iter().any(|l| l.anim == "Rifle_Burst" && l.upper));
        // b faces a, then dies and stays dead.
        let st = b.state(&m, 1, 7.9, &lens);
        let death = st.layers.iter().find(|l| l.anim == "DeathF").unwrap();
        assert_eq!(death.weight, 1.0);
        assert!((death.time - 1.5).abs() < 1e-4);
        assert!(wrap_pi(b.yaw(1, 3.0) - std::f32::consts::PI).abs() < 0.5);
    }

    #[test]
    fn walks_up_to_another_actor_and_steps_twice_a_cycle() {
        let mut m = duel();
        m.actors[0].moves = vec![Move {
            start: 0.0,
            to_actor: Some("b".into()),
            stop_short: 200.0,
            gait: Gait::Walk,
            ..Default::default()
        }];
        let b = Blocking::new(&m, &[(Vec3::ZERO, 0.0), (Vec3::new(1000.0, 0.0, 0.0), 0.0)]);
        let s = b.segments(0)[0];
        assert!((s.to.x - 800.0).abs() < 1e-3);
        assert!((s.t1 - 800.0 / 176.0).abs() < 1e-3);
        let steps = b.footsteps(&m, &|_, n| lens(n));
        assert!(steps.iter().all(|(_, a)| *a == 0));
        // 1.2 s cycle, step every 0.6 s over ~4.5 s.
        assert!((7..=8).contains(&steps.len()), "{}", steps.len());
    }

    #[test]
    fn one_shot_gesture_ends_and_shots_follow_the_rate() {
        let mut m = duel();
        m.actors[0].anims.push(AnimClip {
            start: 6.0,
            name: "gesture_cheer".into(),
            looping: false,
            ..Default::default()
        });
        let b = Blocking::new(&m, &[(Vec3::ZERO, 0.0), (Vec3::new(2000.0, 0.0, 0.0), 0.0)]);
        assert!(b
            .state(&m, 0, 6.5, &lens)
            .layers
            .iter()
            .any(|l| l.anim == "gesture_cheer"));
        assert!(!b
            .state(&m, 0, 7.5, &lens)
            .layers
            .iter()
            .any(|l| l.anim == "gesture_cheer"));
        let shots = Blocking::shots(&m);
        assert_eq!(shots.len(), 8);
        assert!((shots[1].t - 4.125).abs() < 1e-4);
    }

    #[test]
    fn distant_move_caps_yaw_samples() {
        let mut m = Movie::default();
        let mut a = Actor::default();
        a.moves.push(Move {
            start: 36_001.0,
            to: Some([440.0, 0.0, 0.0]),
            ..Default::default()
        });
        m.actors.push(a);
        let b = Blocking::new(&m, &[(Vec3::ZERO, 0.0)]);
        assert_eq!(b.yaw_tables[0].len(), 2_160_002);
    }

    #[test]
    fn held_clip_without_loop_flag_stays_on_last_frame() {
        let m: Movie =
            serde_json::from_str(r#"{"actors":[{"anims":[{"name":"DeathB","hold":true}]}]}"#)
                .unwrap();
        let b = Blocking::new(&m, &[(Vec3::ZERO, 0.0)]);
        let state = b.state(&m, 0, 1.25, &|_| Some(1.0));
        let clip = state.layers.last().unwrap();
        assert_eq!(clip.time, 1.0);
        assert!(!clip.looping);
    }
}
