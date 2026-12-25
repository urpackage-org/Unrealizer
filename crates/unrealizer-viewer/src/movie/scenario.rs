// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Scenario templates: whole little scenes with acting, weapons, effects,
//! sound and camera coverage, written as an ordinary shot file you can edit.

use std::path::{Path, PathBuf};

use glam::Vec3;

use super::{
    Actor, AnimClip, CameraKey, CameraTrack, Cut, FadeKey, Fire, FireKind, Gait, Interp, Move,
    Movie, Music, SoundCue, SoundRef, Title, WeaponSpec,
};
use crate::scene::ViewMesh;

/// One side of a duel.
#[derive(Debug, Clone, Default)]
pub struct Fighter {
    pub source: PathBuf,
    pub asset: Option<String>,
    pub weapon: Option<WeaponSpec>,
    pub kind: FireKind,
    /// Played once per shot.
    pub shot_sound: Option<SoundRef>,
    /// Played once when the burst starts (a looping gun like the minigun).
    pub burst_sound: Option<SoundRef>,
    /// Standing height in map units (0: assume 200).
    pub height: f32,
}

impl Fighter {
    fn h(&self) -> f32 {
        if self.height > 1.0 {
            self.height
        } else {
            200.0
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DuelSpec {
    pub map: PathBuf,
    pub a: Fighter,
    pub b: Fighter,
    pub music: Option<PathBuf>,
    /// Use this pair of player starts instead of picking one.
    pub spawns: Option<(usize, usize)>,
}

/// Distance along `dir` (unit) from `origin` to the first map triangle,
/// up to `max` (Möller-Trumbore over every triangle).
pub fn ray_hit(map: &ViewMesh, origin: Vec3, dir: Vec3, max: f32) -> Option<f32> {
    let end = origin + dir * max;
    let (lo, hi) = (origin.min(end), origin.max(end));
    let mut best: Option<f32> = None;
    for tri in map.indices.as_chunks::<3>().0 {
        let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| {
            map.positions
                .get(i as usize)
                .map_or(Vec3::splat(f32::NAN), |v| Vec3::from(*v))
        });
        let tmin = a.min(b).min(c);
        let tmax = a.max(b).max(c);
        if tmax.x < lo.x
            || tmin.x > hi.x
            || tmax.y < lo.y
            || tmin.y > hi.y
            || tmax.z < lo.z
            || tmin.z > hi.z
        {
            continue;
        }
        let e1 = b - a;
        let e2 = c - a;
        let p = dir.cross(e2);
        let det = e1.dot(p);
        if det.abs() < 1e-7 || !det.is_finite() {
            continue;
        }
        let inv = 1.0 / det;
        let s = origin - a;
        let u = s.dot(p) * inv;
        if !(0.0..=1.0).contains(&u) {
            continue;
        }
        let q = s.cross(e1);
        let v = dir.dot(q) * inv;
        if v < 0.0 || u + v > 1.0 {
            continue;
        }
        let t = e2.dot(q) * inv;
        if t > 0.5 && t < max && best.is_none_or(|b| t < b) {
            best = Some(t);
        }
    }
    best
}

/// True when nothing in the map blocks the straight line `a`-`b`.
pub fn line_clear(map: &ViewMesh, a: Vec3, b: Vec3) -> bool {
    let d = b - a;
    let len = d.length();
    len < 1.0 || ray_hit(map, a, d / len, len).is_none()
}

/// Pull a camera in towards what it looks at until the map no longer
/// blocks the view (keeps a little clearance from the wall).
fn clear_camera(map: &ViewMesh, look: Vec3, cam: Vec3) -> Vec3 {
    let d = cam - look;
    let len = d.length();
    if len < 1.0 {
        return cam;
    }
    match ray_hit(map, look, d / len, len) {
        Some(hit) => {
            let distance = (hit - 24.0).max(len * 0.25);
            look + d / len * if distance >= hit { hit * 0.9 } else { distance }
        }
        None => cam,
    }
}

/// Two player starts that face off well: 700-1800 units apart at about the
/// same height with a clear line between them (closest to 1100 wins).
pub fn pick_arena(map: &ViewMesh) -> Option<(usize, usize)> {
    pick_arena_with(map, true).or_else(|| pick_arena_with(map, false))
}

fn pick_arena_with(map: &ViewMesh, need_floor: bool) -> Option<(usize, usize)> {
    let s = &map.spawns;
    let mut best: Option<((usize, usize), f32)> = None;
    for i in 0..s.len() {
        for j in i + 1..s.len() {
            let (a, b) = (s[i].position, s[j].position);
            let flat = (b - a).truncate().length();
            if !(700.0..=1800.0).contains(&flat) || (b.z - a.z).abs() > 90.0 {
                continue;
            }
            let score = (flat - 1100.0).abs();
            if best.is_some_and(|(_, s)| s <= score) {
                continue;
            }
            if line_clear(map, a + Vec3::Z * 30.0, b + Vec3::Z * 30.0)
                && (!need_floor || flat_floor(map, a, b))
            {
                best = Some(((i, j), score));
            }
        }
    }
    best.map(|(p, _)| p)
}

/// How far each fighter walks towards the other, as a share of the gap.
const CLOSE_IN: f32 = 0.3;

/// True when the floor between `a` and `b` stays level (no pit or step to
/// fall into on the way).
fn flat_floor(map: &ViewMesh, a: Vec3, b: Vec3) -> bool {
    let floor = |p: Vec3| crate::photo::floor_below(map, p + Vec3::Z * 10.0);
    let Some(fa) = floor(a) else { return false };
    // Only the stretch each fighter walks (CLOSE_IN of the way from each end).
    (1..=12).all(|k| {
        let f = k as f32 / 13.0;
        let f = if f < 0.5 {
            f * 2.0 * CLOSE_IN
        } else {
            1.0 - (1.0 - f) * 2.0 * CLOSE_IN
        };
        let p = a.lerp(b, f);
        floor(p.with_z(a.z)).is_some_and(|f| (f - fa).abs() < 24.0)
    })
}

fn key(t: f32, pos: Vec3, look: Vec3, fov: f32) -> CameraKey {
    CameraKey {
        t,
        pos: pos.to_array(),
        look_at: Some(look.to_array()),
        fov: Some(fov),
        focus: Some(pos.distance(look)),
        ..Default::default()
    }
}

/// A short duel: the two square up, one taunts, both close in, A opens
/// fire, B answers and goes down, A celebrates. Five camera setups cut
/// together, music under it, gun sounds and footsteps on the actors.
pub fn duel(spec: &DuelSpec, map: &ViewMesh) -> anyhow::Result<Movie> {
    let (ia, ib) = spec
        .spawns
        .or_else(|| pick_arena(map))
        .ok_or_else(|| anyhow::anyhow!("no two player starts with a clear line between them"))?;
    let floor = |p: Vec3| crate::photo::floor_below(map, p + Vec3::Z * 10.0).unwrap_or(p.z - 40.0);
    let sa = map
        .spawns
        .get(ia)
        .ok_or_else(|| anyhow::anyhow!("no player start {ia}"))?;
    let sb = map
        .spawns
        .get(ib)
        .ok_or_else(|| anyhow::anyhow!("no player start {ib}"))?;
    let pa = Vec3::new(sa.position.x, sa.position.y, floor(sa.position));
    let pb = Vec3::new(sb.position.x, sb.position.y, floor(sb.position));
    let d = (pb - pa).truncate().extend(0.0).normalize_or(Vec3::X);
    // The side with more room for the wide shot.
    let mid = (pa + pb) * 0.5 + Vec3::Z * spec.a.h() * 0.5;
    let left = Vec3::new(-d.y, d.x, 0.0);
    let room = |n: Vec3| {
        ray_hit(
            map,
            mid + Vec3::Z * 60.0,
            (n + Vec3::Z * 0.15).normalize(),
            1200.0,
        )
        .unwrap_or(1200.0)
    };
    let n = if room(left) >= room(-left) {
        left
    } else {
        -left
    };
    let close = CLOSE_IN;
    let a_stop = pa + (pb - pa) * close;
    let b_stop = pb + (pa - pb) * close;
    let (ha, hb) = (spec.a.h(), spec.b.h());
    // Camera setups were laid out for a 100-unit figure.
    let k = ha.max(hb) / 100.0;
    let chest = hb * 0.62;
    let head = ha * 0.88;

    let id_a = spec.a.asset.clone().unwrap_or_else(|| "a".into());
    let mut id_b = spec.b.asset.clone().unwrap_or_else(|| "b".into());
    if id_b == id_a {
        id_b.push_str("_2");
    }
    let yaw_to = |from: Vec3, to: Vec3| (to - from).y.atan2((to - from).x).to_degrees();

    let mut a = Actor {
        id: id_a.clone(),
        source: spec.a.source.clone(),
        asset: spec.a.asset.clone(),
        position: pa.to_array(),
        yaw: yaw_to(pa, pb),
        face: Some(id_b.clone()),
        weapon: spec.a.weapon.clone(),
        ..Default::default()
    };
    let mut b = Actor {
        id: id_b.clone(),
        source: spec.b.source.clone(),
        asset: spec.b.asset.clone(),
        position: pb.to_array(),
        yaw: yaw_to(pb, pa),
        face: Some(id_a.clone()),
        weapon: spec.b.weapon.clone(),
        ..Default::default()
    };
    // Square up, taunt, close in.
    b.anims.push(AnimClip {
        start: 0.9,
        name: "Gesture_Taunt01".into(),
        looping: false,
        ..Default::default()
    });
    for (act, from, to) in [(&mut a, pa, a_stop), (&mut b, pb, b_stop)] {
        act.moves.push(Move {
            start: 3.0,
            to: Some((to - from).to_array()),
            gait: Gait::Run,
            ..Default::default()
        });
    }
    // A opens up, B answers, B goes down, A celebrates.
    let a_fire = Fire {
        start: 4.4,
        duration: 2.0,
        rate: if spec.a.kind == FireKind::Tracer {
            14.0
        } else {
            1.5
        },
        kind: spec.a.kind,
        target: Some(id_b.clone()),
        spread: 20.0,
        sound: spec.a.shot_sound.clone(),
        ..Default::default()
    };
    let b_fire = Fire {
        start: 4.6,
        duration: 1.6,
        rate: if spec.b.kind == FireKind::Tracer {
            12.0
        } else {
            1.4
        },
        kind: spec.b.kind,
        target: Some(id_a.clone()),
        spread: 70.0,
        sound: spec.b.shot_sound.clone(),
        ..Default::default()
    };
    let mut sounds = Vec::new();
    for (f, side, id) in [(&a_fire, &spec.a, &id_a), (&b_fire, &spec.b, &id_b)] {
        if let Some(s) = &side.burst_sound {
            sounds.push(SoundCue {
                t: f.start,
                sound: s.clone(),
                actor: Some(id.clone()),
            });
        }
    }
    a.fire.push(a_fire);
    b.fire.push(b_fire);
    b.anims.push(AnimClip {
        start: 6.45,
        name: "DeathB".into(),
        looping: false,
        hold: true,
        ..Default::default()
    });
    a.anims.push(AnimClip {
        start: 7.6,
        name: "gesture_cheer".into(),
        looping: false,
        ..Default::default()
    });

    // Coverage.
    let mut cams = Vec::new();
    let mut cuts = Vec::new();
    let mut shot = |id: &str, t: f32, keys: Vec<CameraKey>| {
        cams.push(CameraTrack {
            id: id.into(),
            interp: Interp::Smooth,
            keys,
        });
        cuts.push(Cut {
            t,
            camera: id.into(),
        });
    };
    let wide_look = mid;
    // First spot (farthest first) that sees both fighters' chests.
    let sees = |cam: Vec3| {
        line_clear(map, cam, pa + Vec3::Z * ha * 0.6)
            && line_clear(map, cam, pb + Vec3::Z * hb * 0.6)
    };
    let span = (pb - pa).truncate().length();
    let mut wide0 = clear_camera(
        map,
        wide_look,
        mid + n * 900.0 + Vec3::Z * ha * 1.6 - d * 120.0,
    );
    'search: for dist in [0.7f32, 0.85, 0.55, 1.0] {
        for side in [n, -n] {
            for along in [0.0f32, -0.35, 0.35, -0.6, 0.6] {
                for lift in [1.4f32, 0.9, 2.0] {
                    let cam = mid + side * span * dist + d * span * along + Vec3::Z * ha * lift;
                    if sees(cam) && line_clear(map, cam, wide_look) {
                        wide0 = cam;
                        break 'search;
                    }
                }
            }
        }
    }
    // Lens that fits both fighters with a little room.
    let wide_fov = {
        let dist = wide0.distance(wide_look).max(1.0);
        let half_w = span * 0.62 / dist;
        super::vertical_to_unreal_fov(2.0 * (half_w / (16.0 / 9.0)).atan()).clamp(30.0, 80.0)
    };
    let push = (wide_look - wide0) * 0.12;
    let wide1 = if sees(wide0 + push) {
        wide0 + push
    } else {
        wide0
    };
    shot(
        "wide",
        0.0,
        vec![
            key(0.0, wide0, wide_look, wide_fov),
            key(3.0, wide1, wide_look, wide_fov * 0.95),
        ],
    );
    let behind = |p: Vec3| p - d * 190.0 * k + n * 70.0 * k + Vec3::Z * ha * 1.05;
    let b_chest = |p: Vec3| p + Vec3::Z * chest;
    shot(
        "chase",
        3.0,
        vec![
            key(
                3.0,
                clear_camera(map, pa + Vec3::Z * head, behind(pa)),
                b_chest(pb),
                70.0,
            ),
            key(
                4.4,
                clear_camera(map, a_stop + Vec3::Z * head, behind(a_stop)),
                b_chest(b_stop),
                62.0,
            ),
        ],
    );
    let ots = clear_camera(
        map,
        a_stop + Vec3::Z * head,
        a_stop - d * 130.0 * k + n * 62.0 * k + Vec3::Z * ha * 0.98,
    );
    shot(
        "over-shoulder",
        4.4,
        vec![
            key(4.4, ots, b_chest(b_stop), 50.0),
            key(6.4, ots + (n * 25.0 + d * 30.0) * k, b_chest(b_stop), 46.0),
        ],
    );
    let fall_look = b_stop + Vec3::Z * hb * 0.35 - d * 40.0 * k;
    let fall = clear_camera(
        map,
        fall_look,
        b_stop - d * 300.0 * k + n * 190.0 * k + Vec3::Z * hb * 1.25,
    );
    shot(
        "takedown",
        6.4,
        vec![
            key(6.4, fall, fall_look, 42.0),
            key(7.8, fall + n * 30.0 * k, fall_look - d * 20.0 * k, 38.0),
        ],
    );
    let hero_look = a_stop + Vec3::Z * ha * 0.75;
    let hero0 = clear_camera(
        map,
        hero_look,
        a_stop + d * 210.0 * k + n * 90.0 * k + Vec3::Z * ha,
    );
    let hero1 = clear_camera(
        map,
        hero_look,
        a_stop + d * 180.0 * k - n * 40.0 * k + Vec3::Z * ha * 0.9,
    );
    shot(
        "hero",
        7.8,
        vec![
            key(7.8, hero0, hero_look, 45.0),
            key(10.5, hero1, hero_look, 40.0),
        ],
    );

    let duration = 10.5;
    let name = spec
        .map
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let fade = |t: f32, amount: f32| FadeKey {
        t,
        amount,
        color: [0.0; 3],
    };
    Ok(Movie {
        title: format!("{id_a} vs {id_b}"),
        duration: Some(duration),
        style: Some("cinematic".into()),
        map: Some(spec.map.clone()),
        actors: vec![a, b],
        cameras: cams,
        cuts,
        fade: vec![
            fade(0.0, 1.0),
            fade(0.7, 0.0),
            fade(9.7, 0.0),
            fade(duration, 1.0),
        ],
        titles: vec![Title {
            start: 0.4,
            end: 2.7,
            text: format!("{id_a}  vs  {id_b}"),
            subtitle: Some(name),
            ..Default::default()
        }],
        music: spec.music.as_ref().map(|m| Music {
            sound: SoundRef {
                file: m.clone(),
                object: None,
                volume: Some(0.55),
            },
            start: 0.0,
            offset: 0.0,
            fade_in: 0.5,
            fade_out: 1.5,
        }),
        sounds,
        source: Some("Scenario: duel".into()),
        ..Default::default()
    })
}

/// The map's own music in a UT2004 install (`DM-Rankin` -> `Music/KR-Rankin.ogg`).
pub fn map_music(map: &Path) -> Option<PathBuf> {
    let stem = map.file_stem()?.to_string_lossy().into_owned();
    let short = stem
        .split_once('-')
        .map_or(stem.as_str(), |(_, s)| s)
        .to_ascii_lowercase();
    let dir = map.parent()?.parent()?.join("Music");
    let mut names: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            n.ends_with(".ogg") && n.contains(&short)
        })
        .collect();
    names.sort();
    names.into_iter().next()
}

/// UT2004 weapons the scene tools offer: (key, label).
pub const WEAPONS: [(&str, &str); 7] = [
    ("minigun", "Minigun"),
    ("shock", "Shock rifle"),
    ("link", "Link gun"),
    ("rocket", "Rocket launcher"),
    ("flak", "Flak cannon"),
    ("assault", "Assault rifle"),
    ("sniper", "Lightning gun"),
];

/// A UT2004 weapon: its third-person mesh, how it fires, its sounds.
#[derive(Debug, Clone, Default)]
pub struct WeaponKit {
    pub weapon: Option<WeaponSpec>,
    pub kind: FireKind,
    pub shot_sound: Option<SoundRef>,
    pub burst_sound: Option<SoundRef>,
}

impl WeaponKit {
    /// A burst of this weapon at `start` towards `target`.
    pub fn burst(&self, start: f32, duration: f32, target: Option<String>) -> Fire {
        Fire {
            start,
            duration,
            rate: if self.kind == FireKind::Tracer {
                14.0
            } else {
                1.5
            },
            kind: self.kind,
            target,
            spread: 24.0,
            sound: self.shot_sound.clone(),
            ..Default::default()
        }
    }
}

/// The UT2004 install a character package sits in
/// (`<game>/Animations/X.ukx` -> `<game>`).
pub fn game_dir(character: &Path) -> Option<PathBuf> {
    character
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
}

/// Weapon key ([`WEAPONS`]) for a weapon mesh name such as `Minigun_3rd`.
pub fn weapon_key(mesh: &str) -> &'static str {
    let m = mesh.to_ascii_lowercase();
    match () {
        _ if m.starts_with("shock") => "shock",
        _ if m.starts_with("link") => "link",
        _ if m.starts_with("rocket") => "rocket",
        _ if m.starts_with("flak") => "flak",
        _ if m.starts_with("assault") => "assault",
        _ if m.starts_with("sniper") || m.starts_with("lightning") => "sniper",
        _ => "minigun",
    }
}

/// `weapon` ([`WEAPONS`] key) from the install `game` (None: no mesh or sounds).
pub fn weapon_kit(game: Option<&Path>, weapon: &str) -> WeaponKit {
    let weapons = game.map(|g| g.join("Animations/Weapons.ukx"));
    let sounds = game.map(|g| g.join("Sounds/WeaponSounds.uax"));
    let (mesh, kind, shot, burst) = match weapon.to_ascii_lowercase().as_str() {
        "shock" | "shockrifle" => (
            "ShockRifle_3rd",
            FireKind::Beam,
            Some("BShockRifleFire"),
            None,
        ),
        "link" | "linkgun" => ("LinkGun_3rd", FireKind::Beam, Some("BLinkGunFire"), None),
        "rocket" | "rocketlauncher" => (
            "RocketLauncher_3rd",
            FireKind::Bolt,
            Some("BRocketLauncherFire"),
            None,
        ),
        "flak" | "flakcannon" => ("Flak_3rd", FireKind::Bolt, Some("BFlakCannonFire"), None),
        "assault" | "assaultrifle" => (
            "AssaultRifle_3rd",
            FireKind::Tracer,
            Some("BAssaultRifleFire"),
            None,
        ),
        "sniper" | "lightning" => ("Sniper_3rd", FireKind::Beam, Some("BSniperRifleFire"), None),
        _ => ("Minigun_3rd", FireKind::Tracer, None, Some("BMiniGunFire")),
    };
    let sound = |name: Option<&str>| {
        let file = sounds.clone().filter(|p| p.is_file())?;
        Some(SoundRef {
            file,
            object: Some(name?.to_string()),
            volume: Some(0.8),
        })
    };
    WeaponKit {
        weapon: weapons.filter(|p| p.is_file()).map(|source| WeaponSpec {
            source,
            asset: Some(mesh.into()),
            ..Default::default()
        }),
        kind,
        shot_sound: sound(shot),
        burst_sound: sound(burst),
    }
}

/// A UT2004 fighter with `weapon`, its mesh and sounds found from the
/// character package's install.
pub fn ut2004_fighter(character: &Path, asset: Option<&str>, weapon: &str) -> Fighter {
    let kit = weapon_kit(game_dir(character).as_deref(), weapon);
    Fighter {
        source: character.to_path_buf(),
        asset: asset.map(str::to_string),
        weapon: kit.weapon,
        kind: kit.kind,
        shot_sound: kit.shot_sound,
        burst_sound: kit.burst_sound,
        height: 0.0,
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::scene::{AssetKind, Spawn, ViewSection};

    pub(in crate::movie) fn room() -> ViewMesh {
        // A floor 4000 square at z=0 and a wall across x=2500.
        let mut m = ViewMesh {
            name: "room".into(),
            kind: AssetKind::StaticMesh,
            game: None,
            source: String::new(),
            meters_per_unit: 0.01,
            positions: vec![
                [-2000.0, -2000.0, 0.0],
                [4000.0, -2000.0, 0.0],
                [4000.0, 2000.0, 0.0],
                [-2000.0, 2000.0, 0.0],
                [2500.0, -2000.0, -10.0],
                [2500.0, 2000.0, -10.0],
                [2500.0, 2000.0, 500.0],
                [2500.0, -2000.0, 500.0],
            ],
            normals: vec![[0.0, 0.0, 1.0]; 8],
            uvs: vec![[0.0; 2]; 8],
            indices: vec![0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7],
            sections: vec![ViewSection {
                material: 0,
                first_index: 0,
                index_count: 12,
            }],
            materials: Vec::new(),
            bones: Vec::new(),
            animation_names: Vec::new(),
            morph_target_count: 0,
            skin: None,
            spawns: Vec::new(),
        };
        let sp = |x: f32| Spawn {
            position: Vec3::new(x, 0.0, 40.0),
            yaw: 0.0,
        };
        // 0-1: 1000 apart, clear. 1-2: 2000 (too far). 0-3: through the wall.
        m.spawns = vec![sp(0.0), sp(1000.0), sp(3000.0), sp(3100.0)];
        m
    }

    #[test]
    fn rays_hit_the_wall_and_the_arena_avoids_it() {
        let m = room();
        let hit = ray_hit(&m, Vec3::new(0.0, 0.0, 100.0), Vec3::X, 5000.0).unwrap();
        assert!((hit - 2500.0).abs() < 1e-2);
        assert!(!line_clear(
            &m,
            Vec3::new(2000.0, 0.0, 50.0),
            Vec3::new(3000.0, 0.0, 50.0)
        ));
        assert_eq!(pick_arena(&m), Some((0, 1)));
    }

    #[test]
    fn duel_scene_has_cast_fire_and_coverage() {
        let m = room();
        let spec = DuelSpec {
            map: "DM-Test.ut2".into(),
            a: Fighter {
                source: "a.ukx".into(),
                asset: Some("Gorge".into()),
                ..Default::default()
            },
            b: Fighter {
                source: "b.ukx".into(),
                asset: Some("Jakob".into()),
                kind: FireKind::Beam,
                ..Default::default()
            },
            ..Default::default()
        };
        let movie = duel(&spec, &m).unwrap();
        assert_eq!(movie.actors.len(), 2);
        assert_eq!(movie.cuts.len(), 5);
        assert_eq!(movie.actors[1].fire[0].kind, FireKind::Beam);
        assert_eq!(movie.actors[0].face.as_deref(), Some("Jakob"));
        // Every camera stays on this side of the wall.
        for c in &movie.cameras {
            for k in &c.keys {
                assert!(k.pos[0] < 2500.0, "{:?}", k.pos);
            }
        }
    }

    #[test]
    fn nearby_wall_stays_behind_the_camera() {
        let map = room();
        let look = Vec3::new(2480.0, 0.0, 100.0);
        let cam = clear_camera(&map, look, look + Vec3::X * 200.0);
        assert!(cam.x < 2500.0 && line_clear(&map, look, cam));
    }

    #[test]
    fn wide_lens_fits_both_fighters() {
        let movie = duel(&DuelSpec::default(), &room()).unwrap();
        let cam = movie.camera_at(0.0).unwrap();
        let look = Vec3::from(movie.cameras[0].keys[0].look_at.unwrap());
        let half_width = cam.eye.distance(look) * (cam.fov_y * 0.5).tan() * 16.0 / 9.0;
        assert!((half_width - 620.0).abs() < 0.01);
    }
}
