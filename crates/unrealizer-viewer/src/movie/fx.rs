// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Weapon effects: muzzle flashes, tracers, beams, bolts and impact sparks,
//! drawn as glowing camera-facing cards in one fixed mesh.
//!
//! The mesh never changes shape: each frame only its vertex positions move
//! (through a pose), so effects cost no re-upload. Unused cards collapse to
//! a point. Cards are additive and unlit with bright HDR colours, so the
//! cinematic look's bloom makes them glow.

use std::sync::Arc;

use glam::Vec3;

use super::acting::{Blocking, Shot};
use super::{FireKind, Movie};
use crate::anim::Pose;
use crate::scene::{AssetKind, Surface, ViewImage, ViewMaterial, ViewMesh, ViewSection};
use unrealizer_core::ir::material::BlendMode;

/// Cards per material slot.
const CARDS: usize = 96;
/// How bright the effects are (HDR multiplier on their colour).
const INTENSITY: f32 = 6.0;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Card {
    /// A round glow at `pos`, `size` across.
    Glow { pos: Vec3, size: f32 },
    /// A soft line from `a` to `b`, `width` wide.
    Streak { a: Vec3, b: Vec3, width: f32 },
}

/// One glowing card in a colour slot.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Placed {
    color: usize,
    card: Card,
}

/// The effect mesh and its colour slots.
pub struct FxRig {
    pub mesh: Arc<ViewMesh>,
    /// Linear colours; slot 0 is the white-hot core.
    colors: Vec<[f32; 3]>,
}

fn glow_image() -> ViewImage {
    let n = 64u32;
    let mut pixels = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let dx = (x as f32 + 0.5) / n as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / n as f32 * 2.0 - 1.0;
            let r2 = dx * dx + dy * dy;
            let v = ((-r2 * 5.0).exp() - (-5.0f32).exp()).max(0.0) / (1.0 - (-5.0f32).exp());
            let b = (v * 255.0).round() as u8;
            pixels.extend_from_slice(&[b, b, b, b]);
        }
    }
    ViewImage {
        name: "fx_glow".into(),
        width: n,
        height: n,
        pixels,
    }
}

fn streak_image() -> ViewImage {
    let (w, h) = (16u32, 64u32);
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            // Across the streak (U) a soft falloff; along it (V) soft ends.
            let u = (x as f32 + 0.5) / w as f32 * 2.0 - 1.0;
            let v = (y as f32 + 0.5) / h as f32;
            let across = (-u * u * 4.0).exp();
            let ends = (v.min(1.0 - v) * 8.0).min(1.0);
            let b = (across * ends * 255.0).round() as u8;
            pixels.extend_from_slice(&[b, b, b, b]);
        }
    }
    ViewImage {
        name: "fx_streak".into(),
        width: w,
        height: h,
        pixels,
    }
}

fn material(name: &str, color: [f32; 3], image: &Arc<ViewImage>) -> ViewMaterial {
    ViewMaterial {
        name: name.into(),
        base_color: [
            color[0] * INTENSITY,
            color[1] * INTENSITY,
            color[2] * INTENSITY,
            1.0,
        ],
        texture: Some(image.clone()),
        normal_map: None,
        masked: false,
        blend_mode: BlendMode::Additive,
        alpha_cutoff: 0.0,
        unlit: true,
        one_sided: false,
        surface: Surface::default(),
    }
}

impl FxRig {
    /// A rig for every fire colour in the movie, or `None` without fire.
    pub fn for_movie(movie: &Movie) -> Option<Self> {
        let mut colors = vec![[1.0, 0.95, 0.85]];
        for a in &movie.actors {
            for f in &a.fire {
                let c = f.color();
                if !colors.contains(&c) {
                    colors.push(c);
                }
            }
        }
        if colors.len() == 1 {
            return None;
        }
        let glow = Arc::new(glow_image());
        let streak = Arc::new(streak_image());
        let mut mesh = ViewMesh {
            name: "Effects".into(),
            kind: AssetKind::StaticMesh,
            game: None,
            source: "movie effects".into(),
            meters_per_unit: 0.01,
            positions: Vec::new(),
            normals: Vec::new(),
            uvs: Vec::new(),
            indices: Vec::new(),
            sections: Vec::new(),
            materials: Vec::new(),
            bones: Vec::new(),
            animation_names: Vec::new(),
            morph_target_count: 0,
            skin: None,
            spawns: Vec::new(),
        };
        // Per colour: a glow slot then a streak slot, CARDS quads each.
        for (ci, c) in colors.iter().enumerate() {
            for (kind, img) in [("glow", &glow), ("streak", &streak)] {
                let mat = mesh.materials.len();
                mesh.materials
                    .push(material(&format!("fx_{kind}_{ci}"), *c, img));
                let first_index = mesh.indices.len() as u32;
                for _ in 0..CARDS {
                    let base = mesh.positions.len() as u32;
                    for uv in [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]] {
                        mesh.positions.push([0.0; 3]);
                        mesh.normals.push([0.0, 0.0, 1.0]);
                        mesh.uvs.push(uv);
                    }
                    mesh.indices.extend_from_slice(&[
                        base,
                        base + 1,
                        base + 2,
                        base,
                        base + 2,
                        base + 3,
                    ]);
                }
                mesh.sections.push(ViewSection {
                    material: mat,
                    first_index,
                    index_count: (CARDS * 6) as u32,
                });
            }
        }
        Some(FxRig {
            mesh: Arc::new(mesh),
            colors,
        })
    }

    fn color_slot(&self, c: [f32; 3]) -> usize {
        self.colors.iter().position(|x| *x == c).unwrap_or(0)
    }

    /// Vertex positions for every effect alive at `t`. `muzzle(actor)` is
    /// where the actor's shots leave from now; `aim(shot)` where it lands.
    pub fn pose(
        &self,
        movie: &Movie,
        shots: &[Shot],
        t: f32,
        eye: Vec3,
        muzzle: &dyn Fn(usize) -> Vec3,
        aim: &dyn Fn(&Shot) -> Vec3,
    ) -> Pose {
        let mut cards = Vec::new();
        for shot in shots {
            let age = t - shot.t;
            if !(0.0..=2.0).contains(&age) {
                continue;
            }
            let f = &movie.actors[shot.actor].fire[shot.fire];
            let color = self.color_slot(f.color());
            effects_for(
                f.kind,
                color,
                age,
                muzzle(shot.actor),
                aim(shot),
                shot.n,
                &mut cards,
            );
        }
        let n = self.mesh.positions.len();
        let mut positions = vec![[0.0f32; 3]; n];
        let mut normals = vec![[0.0f32, 0.0, 1.0]; n];
        // Next free card per (colour, kind) slot.
        let mut used = vec![0usize; self.colors.len() * 2];
        for p in cards {
            let kind = matches!(p.card, Card::Streak { .. }) as usize;
            let slot = p.color * 2 + kind;
            if used[slot] >= CARDS {
                continue;
            }
            let card = slot * CARDS + used[slot];
            used[slot] += 1;
            let corners = match p.card {
                Card::Glow { pos, size } => {
                    let to_eye = (eye - pos).normalize_or(Vec3::Z);
                    let right = to_eye.cross(Vec3::Z).normalize_or(Vec3::X) * (size * 0.5);
                    let up = right.cross(to_eye).normalize_or(Vec3::Y) * (size * 0.5);
                    [
                        pos - right - up,
                        pos + right - up,
                        pos + right + up,
                        pos - right + up,
                    ]
                }
                Card::Streak { a, b, width } => {
                    let axis = b - a;
                    let mid = (a + b) * 0.5;
                    let to_eye = (eye - mid).normalize_or(Vec3::Z);
                    let side = axis.cross(to_eye).normalize_or(Vec3::X) * (width * 0.5);
                    [a - side, a + side, b + side, b - side]
                }
            };
            let normal = (eye - corners[0]).normalize_or(Vec3::Z);
            for (k, c) in corners.iter().enumerate() {
                positions[card * 4 + k] = c.to_array();
                normals[card * 4 + k] = normal.to_array();
            }
        }
        Pose {
            positions,
            normals,
            bones: Vec::new(),
        }
    }
}

/// A repeatable pseudo-random unit vector for shot `n`, spark `k`.
fn scatter(n: usize, k: usize) -> Vec3 {
    let h = |x: u32| {
        let mut x = x.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
        x ^= x >> 15;
        x = x.wrapping_mul(0x2C1B_3C6D);
        x ^= x >> 12;
        (x & 0xFFFF) as f32 / 65535.0
    };
    let seed = (n as u32).wrapping_mul(31).wrapping_add(k as u32 * 7919);
    let a = h(seed) * std::f32::consts::TAU;
    let z = h(seed ^ 0xA5A5) * 2.0 - 1.0;
    let r = (1.0 - z * z).max(0.0).sqrt();
    Vec3::new(a.cos() * r, a.sin() * r, z)
}

/// Units per second each kind travels (beams are instant).
fn travel_speed(kind: FireKind) -> f32 {
    match kind {
        FireKind::Tracer => 9000.0,
        FireKind::Beam => f32::INFINITY,
        FireKind::Bolt => 2200.0,
    }
}

fn effects_for(
    kind: FireKind,
    color: usize,
    age: f32,
    muzzle: Vec3,
    hit: Vec3,
    n: usize,
    out: &mut Vec<Placed>,
) {
    let core = 0;
    let dist = (hit - muzzle).length().max(1.0);
    let dir = (hit - muzzle) / dist;
    let travel = dist / travel_speed(kind);

    // Muzzle flash: a quick white core inside a coloured bloom.
    if age < 0.07 {
        let k = 1.0 - age / 0.07;
        let big = if kind == FireKind::Tracer { 34.0 } else { 46.0 };
        out.push(Placed {
            color,
            card: Card::Glow {
                pos: muzzle,
                size: big * (0.6 + 0.4 * k),
            },
        });
        out.push(Placed {
            color: core,
            card: Card::Glow {
                pos: muzzle,
                size: big * 0.45 * k,
            },
        });
        out.push(Placed {
            color,
            card: Card::Streak {
                a: muzzle,
                b: muzzle + dir * big * 1.2 * k,
                width: big * 0.4,
            },
        });
    }

    match kind {
        FireKind::Tracer => {
            if age < travel {
                let head = muzzle + dir * (age * travel_speed(kind));
                let tail = muzzle + dir * ((age * travel_speed(kind)) - 260.0).max(0.0);
                out.push(Placed {
                    color,
                    card: Card::Streak {
                        a: tail,
                        b: head,
                        width: 5.0,
                    },
                });
            }
        }
        FireKind::Beam => {
            if age < 0.3 {
                let k = 1.0 - age / 0.3;
                out.push(Placed {
                    color,
                    card: Card::Streak {
                        a: muzzle,
                        b: hit,
                        width: 14.0 * k + 2.0,
                    },
                });
                out.push(Placed {
                    color: core,
                    card: Card::Streak {
                        a: muzzle,
                        b: hit,
                        width: 4.0 * k,
                    },
                });
            }
        }
        FireKind::Bolt => {
            if age < travel {
                let head = muzzle + dir * (age * travel_speed(kind));
                let tail = muzzle + dir * ((age * travel_speed(kind)) - 140.0).max(0.0);
                out.push(Placed {
                    color,
                    card: Card::Glow {
                        pos: head,
                        size: 30.0,
                    },
                });
                out.push(Placed {
                    color: core,
                    card: Card::Glow {
                        pos: head,
                        size: 12.0,
                    },
                });
                out.push(Placed {
                    color,
                    card: Card::Streak {
                        a: tail,
                        b: head,
                        width: 16.0,
                    },
                });
            }
        }
    }

    // Impact: a flash and sparks flying out (a bigger blast for bolts).
    let since = age - travel.min(10.0);
    let life = if kind == FireKind::Bolt { 0.45 } else { 0.22 };
    if (0.0..life).contains(&since) {
        let k = since / life;
        let size = if kind == FireKind::Bolt { 160.0 } else { 46.0 };
        let back = hit - dir * 8.0;
        out.push(Placed {
            color,
            card: Card::Glow {
                pos: back,
                size: size * (0.5 + 0.8 * k) * (1.0 - k).sqrt(),
            },
        });
        out.push(Placed {
            color: core,
            card: Card::Glow {
                pos: back,
                size: size * 0.35 * (1.0 - k),
            },
        });
        let sparks = if kind == FireKind::Bolt { 10 } else { 5 };
        for s in 0..sparks {
            // Sparks bounce back off the surface towards the shooter.
            let d = (scatter(n, s) - dir * 1.2).normalize_or(Vec3::Z);
            let reach = if kind == FireKind::Bolt { 220.0 } else { 90.0 };
            let head = back + d * (reach * k) - Vec3::Z * (120.0 * k * k);
            let tail = back + d * (reach * k * 0.55) - Vec3::Z * (60.0 * k * k);
            out.push(Placed {
                color: core,
                card: Card::Streak {
                    a: tail,
                    b: head,
                    width: 3.0 * (1.0 - k) + 0.5,
                },
            });
        }
    }
}

/// Where shot `shot` lands: the target actor's chest, a point, or straight
/// ahead, scattered by the burst's spread.
pub fn aim_point(
    movie: &Movie,
    blocking: &Blocking,
    shot: &Shot,
    muzzle: Vec3,
    forward: Vec3,
    chest_height: &dyn Fn(usize) -> f32,
) -> Vec3 {
    let f = &movie.actors[shot.actor].fire[shot.fire];
    let base = if let Some(id) = &f.target {
        movie
            .actors
            .iter()
            .position(|a| &a.id == id)
            .map(|j| blocking.position(j, shot.t) + Vec3::Z * chest_height(j))
    } else {
        None
    }
    .or(f.at.map(Vec3::from))
    .unwrap_or(muzzle + forward * 3000.0);
    base + scatter(shot.n, 99) * f.spread
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::movie::{Actor, Fire};

    fn movie() -> Movie {
        let mut m = Movie::default();
        let mut a = Actor::default();
        a.fire.push(Fire {
            kind: FireKind::Beam,
            ..Default::default()
        });
        m.actors.push(a);
        m
    }

    #[test]
    fn rig_has_a_slot_per_colour_and_places_live_effects_only() {
        let m = movie();
        let rig = FxRig::for_movie(&m).unwrap();
        // White core + the beam colour, glow and streak slots each.
        assert_eq!(rig.mesh.materials.len(), 4);
        assert_eq!(rig.mesh.positions.len(), 4 * CARDS * 4);
        let shots = Blocking::shots(&m);
        let eye = Vec3::new(0.0, -500.0, 100.0);
        let muzzle = |_| Vec3::ZERO;
        let aim = |_: &Shot| Vec3::new(1000.0, 0.0, 0.0);
        let live = rig.pose(&m, &shots, 0.02, eye, &muzzle, &aim);
        let drawn = live.positions.chunks(4).filter(|q| q[0] != q[2]).count();
        assert!(drawn >= 4, "{drawn}");
        let later = rig.pose(&m, &shots, 50.0, eye, &muzzle, &aim);
        assert!(later.positions.iter().all(|p| *p == [0.0; 3]));
    }

    #[test]
    fn no_fire_no_rig() {
        assert!(FxRig::for_movie(&Movie::default()).is_none());
    }
}
