// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Hold the gun the way UT2004's own characters do.
//!
//! UT2004 guns are modelled around the stock hold. Unreal II holds its own
//! guns elsewhere, moves the mount apart from the hand and lets the arms go
//! slack in some runs, so its arms never fit a UT2004 gun. Every armed clip
//! keeps Unreal II's legs, body and timing and takes stock's arms: the same
//! gun direction, the same spot from the shoulders, both hands on the gun.
use super::{
    stance::{mean_angle, spin, Torso, ARMOR_AIM},
    *,
};
use crate::ir::{IrBone, IrBoneTrack};
use crate::ut2004_port::{
    adapters::AttachTag,
    motion::{
        hold_pole_side, limb_chain, pawn_orient_to_local_ue2, qswing, reach_with_clavicle,
        solve_two_bone_ik_opts,
    },
    pose::{cross, dot, len, normalize, qdot, qnorm, qrot},
};

/// Unreal II hands point their fingers along +Y with the palm on +X; stock's
/// point along +X with the palm on -Y. Both have the thumb side on Z.
const TO_STOCK_HAND: Q = [
    0.,
    0.,
    -std::f32::consts::FRAC_1_SQRT_2,
    std::f32::consts::FRAC_1_SQRT_2,
];
/// The stock assault rifle's grip as (forward, right, up) from the socket:
/// RelativeLocation, which the pawn's mesh scale multiplies, then the marker
/// in pawn units.
const RIFLE_OFFSET: V3 = [20., -5., 0.];
const RIFLE_GRIP: V3 = [-5.4, 0., -0.9];
/// How straight the far arm may get, as a share of its length. Stock keeps a
/// bend in it, and a body with wide shoulders brings the gun in to do the same.
const MAX_STRETCH: f32 = 0.93;
/// Rounds of smoothing along an elbow's path.
const ELBOW_PASSES: usize = 4;
/// Stock's knuckles stay within 18 UU of the gun bone while the left hand holds
/// the gun, and are beyond 25 in the moves that let it go.
const LET_GO_UU: [f32; 2] = [19., 27.];
/// Furthest the shoulders may swing in a wait that holds a gun. Stock's waits
/// and most of Unreal II's stay under 20 degrees; Skaarj also look right round
/// behind themselves, which no arm can follow with a gun kept on its aim.
const WAIT_SWING: f32 = 45.;

#[derive(Serialize, Clone)]
pub(super) struct StockArms {
    /// Stock clip the arms follow.
    clip: String,
    /// Turn of the whole body to stock's stance, where the feet stand still.
    pub(super) stance_deg: f32,
    /// Turn of the shoulders over the hips to where stock has them.
    chest_turn_deg: f32,
    #[serde(skip)]
    pub(super) spin: Q,
    /// Furthest either wrist stayed from its place on the gun.
    max_miss_uu: f32,
    /// Furthest the gun came in from stock's place so the left arm could reach.
    max_gun_shift_uu: f32,
}

struct Body<'a> {
    rig: Rig<'a>,
    /// Upper arm, elbow and wrist: right, then left.
    arms: [(usize, usize, usize); 2],
    feet: [usize; 2],
    /// Wrist to knuckles in mesh units, per hand.
    palm: [f32; 2],
}

impl<'a> Body<'a> {
    fn new(mesh: &'a crate::ir::IrSkeletalMesh) -> Result<Self> {
        let rig = Rig::new(mesh);
        let missing = |name: &str| ParseError::MissingExport { name: name.into() };
        let bone = |name: &str| rig.bone(name).ok_or_else(|| missing(name));
        let arms = [
            limb_chain(&rig, "relbow", "rhand").ok_or_else(|| missing("right arm"))?,
            limb_chain(&rig, "lelbow", "lhand").ok_or_else(|| missing("left arm"))?,
        ];
        let feet = [bone("Bip01 L Foot")?, bone("Bip01 R Foot")?];
        let palm = ["R", "L"].map(|side| {
            let root = |finger: &str| {
                rig.bone(&format!("Bip01 {side} Finger{finger}"))
                    .map(|i| len(rig.bind_local[i].1))
            };
            root("1").or_else(|| root("2")).or_else(|| root("0"))
        });
        let [Some(r), Some(l)] = palm else {
            return Err(missing("finger bones"));
        };
        Ok(Self {
            rig,
            arms,
            feet,
            palm: [r, l],
        })
    }

    fn shoulders(&self, pose: &[super::super::pose::Xf]) -> V3 {
        let at = |i: usize| self.rig.bone_pawn(pose, self.arms[i].0);
        scale(add(at(0), at(1)), 0.5)
    }

    fn reach(&self) -> f32 {
        let g = &self.rig.bind_global;
        let (u, m, e) = self.arms[0];
        len(sub(g[m].t, g[u].t)) + len(sub(g[e].t, g[m].t))
    }

    /// A pose `at` a fractional frame; past the last key a loop blends to the first.
    fn pose(&self, seq: &IrAnimSequence, at: f32) -> Vec<super::super::pose::Xf> {
        let last = (seq.num_frames - 1).max(0) as f32;
        if at <= last {
            return self.rig.globals_at(Some(seq), at);
        }
        let keys: Pose = self
            .rig
            .locals_at(seq, last)
            .into_iter()
            .zip(self.rig.locals_at(seq, 0.))
            .map(|(a, b)| mix(a, b, (at - last).min(1.)))
            .collect();
        fk(&self.rig.parents, &keys)
    }

    /// Left foot relative to the right over one cycle, without its mean.
    fn stride(&self, seq: &IrAnimSequence) -> Vec<V3> {
        const STEPS: usize = 64;
        let path: Vec<V3> = (0..STEPS)
            .map(|i| {
                let g = self.pose(seq, i as f32 / STEPS as f32 * seq.num_frames as f32);
                sub(
                    self.rig.bone_pawn(&g, self.feet[0]),
                    self.rig.bone_pawn(&g, self.feet[1]),
                )
            })
            .collect();
        let mean = scale(
            path.iter().fold([0.; 3], |a, &b| add(a, b)),
            1. / STEPS as f32,
        );
        path.into_iter().map(|p| sub(p, mean)).collect()
    }
}

/// Roll the arm about its own length so the elbow folds like a hinge. Every
/// Unreal II pose bends it about the bones' +Z, with +Y down the arm; the IK
/// only places the joints, and a rolled upper arm tears out of its shoulder.
fn hinge_elbow(
    rig: &Rig<'_>,
    locals: &mut Pose,
    (upper, mid, end): (usize, usize, usize),
    target: V3,
    pole: V3,
) {
    let g = fk(&rig.parents, locals);
    let [a, b, c] = [upper, mid, end].map(|i| rig.bone_pawn(&g, i));
    // The elbow sits on the pole's side, also where the arm is almost straight.
    let Some(hinge) = normalize(cross(pole, sub(target, a))) else {
        return;
    };
    for (bone, along) in [(upper, sub(b, a)), (mid, sub(c, b))] {
        let Some(y) = normalize(along) else { return };
        let Some(z) = normalize(sub(hinge, scale(y, dot(hinge, y)))) else {
            return;
        };
        let swing = qswing([0., 1., 0.], y);
        let from = qrot(swing, [0., 0., 1.]);
        let half = 0.5 * dot(cross(from, z), y).atan2(dot(from, z));
        let [x, y, z] = scale(y, half.sin());
        let turn = qnorm(qmul([x, y, z, half.cos()], swing));
        let g = fk(&rig.parents, locals);
        locals[bone].0 = pawn_orient_to_local_ue2(rig, &g, bone, turn);
    }
}

/// Put the feet of a borrowed sidestep where stock has them: the same path from
/// the hip joint, scaled to our legs, with the knee on stock's side. Heavy
/// armour and Skaarj stand turned left, so the body first takes stock's stance;
/// copied joint turns alone send their feet forward.
pub(super) fn step_like_stock(
    (rig, base): (&Rig<'_>, &IrAnimSequence),
    (donor, reference): (&Rig<'_>, &IrAnimSequence),
    src: &IrAnimSequence,
    ours: &mut IrAnimSequence,
) -> Result<()> {
    let missing = || ParseError::MissingExport {
        name: "leg bones".into(),
    };
    let mut keys: Vec<Pose> = (0..ours.num_frames)
        .map(|f| rig.locals_at(ours, f as f32))
        .collect();
    let (torso, stock_torso) = (Torso::new(rig)?, Torso::new(donor)?);
    let stance = stock_torso.hips(donor, &donor.globals_at(Some(src), 0.))
        - torso.hips(rig, &rig.globals_at(Some(ours), 0.));
    for locals in &mut keys {
        torso.face(rig, locals, &ARMOR_AIM, stance, 0.);
    }
    let (own_stand, stock_stand) = (
        rig.globals_at(Some(base), 0.),
        donor.globals_at(Some(reference), 0.),
    );
    for (knee, foot) in [("lknee", "lfoot"), ("rknee", "rfoot")] {
        let leg = limb_chain(rig, knee, foot).ok_or_else(missing)?;
        let their = limb_chain(donor, knee, foot).ok_or_else(missing)?;
        let length = |rig: &Rig<'_>, (u, m, e): (usize, usize, usize)| {
            let at = |i| rig.bone_pawn(&rig.bind_global, i);
            len(sub(at(m), at(u))) + len(sub(at(e), at(m)))
        };
        let ratio = length(rig, leg) / length(donor, their);
        let ankle = rig.bone_pawn(&own_stand, leg.2)[2];
        let stock_ankle = donor.bone_pawn(&stock_stand, their.2)[2];
        for (f, locals) in keys.iter_mut().enumerate() {
            let theirs = donor.globals_at(Some(src), f as f32);
            let hip = rig.bone_pawn(&fk(&rig.parents, locals), leg.0);
            let foot = donor.bone_pawn(&theirs, their.2);
            let step = scale(sub(foot, donor.bone_pawn(&theirs, their.0)), ratio);
            let target = [
                hip[0] + step[0],
                hip[1] + step[1],
                ankle + foot[2] - stock_ankle,
            ];
            let hinge = qrot(donor.bone_rot_pawn(&theirs, their.0), [0., 0., 1.]);
            let pole = cross(sub(target, hip), hinge);
            solve_two_bone_ik_opts(rig, locals, leg.0, leg.1, leg.2, target, pole, true);
            let sole = rig.bone_rot_pawn(&fk(&rig.parents, locals), leg.2);
            hinge_elbow(rig, locals, leg, target, pole);
            let g = fk(&rig.parents, locals);
            locals[leg.2].0 = pawn_orient_to_local_ue2(rig, &g, leg.2, sole);
        }
    }
    *ours = clip_from_keys(ours, &keys, rig.parents.len());
    Ok(())
}

/// Swivel of the elbow about the shoulder-to-hand line, one angle for the whole
/// clip. The hands stay where they are. Stock's elbow sits inside a broader
/// chest, and the shoulder's skin only stretches so far from Unreal II's own
/// poses, so the angle keeps the arm out of the body and near those poses.
#[derive(Clone, Default)]
struct Swivel {
    aa: f32,
    ab: f32,
    bb: f32,
    frames: f32,
    inside: [f32; SWIVELS],
    probed: f32,
}

/// Angles tried, ten degrees apart and at most a quarter turn from stock's elbow.
const SWIVELS: usize = 19;
/// A shoulder rolled half round is as bad as this share of the arm in the body.
const ROLL_COST: f32 = 1.;
/// Frames of a clip that are checked for an arm inside the body.
const PROBED_FRAMES: usize = 5;

impl Swivel {
    fn half_angle(i: usize) -> f32 {
        (5. * i as f32 - 45.).to_radians()
    }

    /// `now` and `own` are the upper arm's orientation, `axis` is unit length.
    fn add(&mut self, now: Q, own: Q, axis: V3) {
        let quarter = qmul([axis[0], axis[1], axis[2], 0.], now);
        let (a, b) = (qdot(now, own), qdot(quarter, own));
        self.aa += a * a;
        self.ab += a * b;
        self.bb += b * b;
        self.frames += 1.;
    }

    fn probe(&mut self, body: &Hull, arm: &[V3], shoulder: V3, axis: V3) {
        for (i, inside) in self.inside.iter_mut().enumerate() {
            let half = Self::half_angle(i);
            let [x, y, z] = scale(axis, half.sin());
            let q = [x, y, z, half.cos()];
            let hits = arm
                .iter()
                .filter(|&&p| body.contains(add(shoulder, qrot(q, sub(p, shoulder)))))
                .count();
            *inside += hits as f32 / arm.len().max(1) as f32;
        }
        self.probed += 1.;
    }

    fn best_half_angle(&self) -> f32 {
        let cost = |i: usize| {
            let (s, c) = Self::half_angle(i).sin_cos();
            let near = self.aa * c * c + 2. * self.ab * s * c + self.bb * s * s;
            self.inside[i] / self.probed.max(1.) + ROLL_COST * (1. - near / self.frames.max(1.))
        };
        let best = (0..SWIVELS).min_by(|&a, &b| cost(a).total_cmp(&cost(b)));
        Self::half_angle(best.unwrap_or(SWIVELS / 2))
    }
}

/// The body's skin without its arms, and the points of each arm that could
/// sink into it: from just above the elbow to the wrist.
struct Skin {
    body: Vec<[usize; 3]>,
    arms: [Vec<usize>; 2],
}

impl Skin {
    fn new(us: &Body<'_>) -> Self {
        let mesh = us.rig.mesh;
        let side: Vec<Option<usize>> = mesh
            .vertices
            .iter()
            .map(|v| {
                let main = v
                    .influences
                    .iter()
                    .max_by(|a, b| a.weight.total_cmp(&b.weight));
                let mut bone = main.map_or(0, |i| i.bone as usize);
                loop {
                    if let Some(arm) = (0..2).find(|&arm| us.arms[arm].0 == bone) {
                        return Some(arm);
                    }
                    if bone == 0 {
                        return None;
                    }
                    bone = usize::try_from(*us.rig.parents.get(bone)?).ok()?;
                }
            })
            .collect();
        let body = mesh
            .indices
            .as_chunks::<3>()
            .0
            .iter()
            .map(|t| [t[0] as usize, t[1] as usize, t[2] as usize])
            .filter(|t| t.iter().all(|&v| side[v].is_none()))
            .collect();
        let arms = [0, 1].map(|arm| {
            let (a, b, c) = us.arms[arm];
            let [a, b, c] = [a, b, c].map(|i| us.rig.bind_global[i].t);
            let (upper, fore) = (sub(b, a), sub(c, b));
            let points: Vec<usize> = (0..mesh.vertices.len())
                .filter(|&v| {
                    let p = mesh.vertices[v].position;
                    side[v] == Some(arm)
                        && dot(sub(p, a), upper) > 0.6 * dot(upper, upper)
                        && dot(sub(p, c), fore) < 0.
                })
                .collect();
            let step = (points.len() / 24).max(1);
            points.into_iter().step_by(step).collect()
        });
        Self { body, arms }
    }
}

/// The posed body as a closed surface.
struct Hull {
    faces: Vec<[V3; 3]>,
    low: V3,
    high: V3,
}

impl Hull {
    fn new(skin: &Skin, points: &[V3]) -> Self {
        let faces: Vec<[V3; 3]> = skin.body.iter().map(|t| t.map(|v| points[v])).collect();
        let corners: Vec<V3> = faces.iter().flatten().copied().collect();
        let (low, high) = super::super::pose::bounds(&corners);
        Self { faces, low, high }
    }

    /// Winding number, which tolerates the open edge where each arm was.
    fn contains(&self, p: V3) -> bool {
        if (0..3).any(|i| p[i] < self.low[i] || p[i] > self.high[i]) {
            return false;
        }
        let half: f32 = self
            .faces
            .iter()
            .map(|t| {
                let [a, b, c] = t.map(|v| sub(v, p));
                let (x, y, z) = (len(a), len(b), len(c));
                dot(a, cross(b, c)).atan2(x * y * z + dot(a, b) * z + dot(b, c) * x + dot(c, a) * y)
            })
            .sum();
        half.abs() > std::f32::consts::PI
    }
}

/// How far into stock's cycle the same foot is forward.
fn step_offset(ours: &[V3], stock: &[V3]) -> f32 {
    let n = stock.len();
    let score = |d: usize| -> f32 {
        ours.iter()
            .enumerate()
            .map(|(i, &p)| dot(p, stock[(i + d) % n]))
            .sum()
    };
    let best = (0..n)
        .max_by(|&a, &b| score(a).total_cmp(&score(b)))
        .unwrap_or(0);
    best as f32 / n as f32
}

/// The stock clip whose hold belongs to this one, if a gun is up in it.
fn counterpart<'a>(name: &str, slot: &Slot, stock: &'a IrCharacter) -> Option<&'a IrAnimSequence> {
    let find = |n: &str| {
        stock
            .animations
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(n) && s.num_frames > 0 && s.rate > 0.)
    };
    let key = name.strip_prefix("U2_").unwrap_or(name);
    let key = key.strip_suffix("Still").unwrap_or(key);
    let key = if key.starts_with("RifleIdle") || (key.starts_with("Idle") && key != name) {
        "Idle_Rifle"
    } else if key.starts_with("BiggunIdle") {
        "Idle_Biggun"
    } else if key.starts_with("Crouch_Turn") {
        "Crouch"
    } else {
        key
    };
    const ARMED: [&str; 15] = [
        "Run",
        "Walk",
        "Crouch",
        "Turn",
        "Swim",
        "Jump",
        "Dodge",
        "WallDodge",
        "DoubleJump",
        "Idle_Rifle",
        "Idle_Biggun",
        "Rifle_",
        "Biggun_",
        "Hit",
        "Weapon_Switch",
    ];
    let armed = ARMED.iter().any(|p| key.starts_with(p));
    let borrowed = slot.agent_action == "stock" && !key.starts_with("Death");
    (armed || borrowed)
        .then(|| find(key).or_else(|| find("Idle_Rifle")))
        .flatten()
}

/// Half angle that turns each frame's elbow onto a smooth path about the line
/// from shoulder to hand. A nearly straight arm says little about where its
/// elbow points, so the bent frames around it decide.
fn steady_elbow(
    rig: &Rig<'_>,
    keys: &[Vec<(Q, V3)>],
    (upper, mid, end): (usize, usize, usize),
    looping: bool,
) -> Vec<f32> {
    let bend: Vec<(V3, V3)> = keys
        .iter()
        .map(|locals| {
            let g = fk(&rig.parents, locals);
            let [a, b, c] = [upper, mid, end].map(|i| rig.bone_pawn(&g, i));
            let axis = normalize(sub(c, a)).unwrap_or([0.; 3]);
            let out = sub(b, a);
            (axis, sub(out, scale(axis, dot(out, axis))))
        })
        .collect();
    let mut path: Vec<V3> = bend.iter().map(|b| b.1).collect();
    let n = path.len();
    for _ in 0..ELBOW_PASSES {
        path = (0..n)
            .map(|i| {
                let (before, after) = if looping {
                    ((i + n - 1) % n, (i + 1) % n)
                } else {
                    (i.saturating_sub(1), (i + 1).min(n - 1))
                };
                let sides = add(path[before], path[after]);
                add(scale(path[i], 0.5), scale(sides, 0.25))
            })
            .collect();
    }
    bend.iter()
        .zip(path)
        .map(|(&(axis, from), to)| 0.5 * dot(cross(from, to), axis).atan2(dot(from, to)))
        .collect()
}

fn loops(name: &str) -> bool {
    let key = name.strip_prefix("U2_").unwrap_or(name);
    is_gait(key)
        || key.contains("Idle")
        || key.contains("_Burst")
        || key.starts_with("Crouch_Turn")
        || ["Crouch", "TurnL", "TurnR", "Swim_Tread"].contains(&key)
}

/// Stock frame for each of our frames.
fn clock(name: &str, ours: &IrAnimSequence, stock: &IrAnimSequence, offset: f32) -> Vec<f32> {
    let key = name.strip_prefix("U2_").unwrap_or(name);
    let (n, m) = (ours.num_frames as f32, stock.num_frames as f32);
    let seconds = |s: &IrAnimSequence| s.num_frames as f32 / s.rate;
    let gait = is_gait(key);
    let looping = loops(name);
    // A shorter stock loop repeats whole times inside ours.
    let cycles = if gait {
        1.
    } else {
        (seconds(ours) / seconds(stock)).round().max(1.)
    };
    (0..ours.num_frames)
        .map(|f| {
            let f = f as f32;
            if looping {
                (f / n * cycles + offset).rem_euclid(1.) * m
            } else if key.contains("_Aimed") {
                (f / ours.rate * stock.rate).min(m - 1.)
            } else if n > 1. {
                f / (n - 1.) * (m - 1.)
            } else {
                0.5 * (m - 1.)
            }
        })
        .collect()
}

/// Both feet stay put, so the whole body can turn to stock's stance.
fn stands(name: &str) -> bool {
    let key = name.strip_prefix("U2_").unwrap_or(name);
    let planted = ["Idle", "Rifle", "Biggun", "Turn", "Crouch", "Weapon_Switch"];
    planted.iter().any(|p| key.starts_with(p)) && !is_gait(key)
}

fn is_gait(key: &str) -> bool {
    ["Run", "Walk", "Crouch", "Swim"].iter().any(|p| {
        key.strip_prefix(p)
            .is_some_and(|d| "FBLR".contains(d) && d.len() == 1)
    })
}

impl BakeReport {
    /// Put stock's sidesteps on the beat of our forward step, as stock has
    /// them: the runtime hands the phase over when the direction changes.
    fn sidestep_beats(
        &self,
        clips: &mut [IrAnimSequence],
        stock: &IrCharacter,
        us: &Body,
        them: &Body,
    ) {
        for gait in ["Run", "Walk", "Crouch"] {
            let forward = format!("{gait}F");
            let find = |clips: &[IrAnimSequence]| clips.iter().position(|s| s.name == forward);
            let (Some(ours), Some(theirs)) = (find(clips), find(&stock.animations)) else {
                continue;
            };
            let offset = step_offset(
                &us.stride(&clips[ours]),
                &them.stride(&stock.animations[theirs]),
            );
            for side in ["L", "R"] {
                let name = format!("{gait}{side}");
                let seq = clips.iter_mut().find(|s| s.name == name);
                let Some(seq) = seq.filter(|_| self.slots[&name].deviation) else {
                    continue;
                };
                let n = seq.num_frames as usize;
                let by = (offset.rem_euclid(1.) * n as f32).round() as usize % n;
                let keys: Vec<_> = (0..n)
                    .map(|f| us.rig.locals_at(seq, ((f + by) % n) as f32))
                    .collect();
                let span = n as f32 / seq.rate;
                for note in &mut seq.notifies {
                    note.time = (note.time - by as f32 / seq.rate).rem_euclid(span);
                }
                seq.notifies.sort_by(|a, b| a.time.total_cmp(&b.time));
                for track in &mut seq.tracks {
                    track.times = (0..n).map(|f| f as f32 / seq.rate).collect();
                    track.rotations = keys.iter().map(|k| qnorm(k[track.bone].0)).collect();
                    track.translations = keys.iter().map(|k| k[track.bone].1).collect();
                }
            }
        }
    }

    /// Replace the gun socket and the arms of every armed clip.
    pub(crate) fn stock_arms(
        &mut self,
        ch: &mut IrCharacter,
        stock: &IrCharacter,
        tags: &mut Vec<AttachTag>,
    ) -> Result<()> {
        let missing = |name: &str| ParseError::MissingExport { name: name.into() };
        let them = Body::new(&stock.mesh)?;
        let gun = them
            .rig
            .bone("Bone_weapon")
            .ok_or_else(|| missing("Bone_weapon"))?;

        // Unreal II's separate arm layers have nothing left to hold.
        let layer = |name: &str| name.starts_with("U2_LG_") || name.starts_with("U2_SH_");
        self.slots.retain(|name, _| !layer(name));
        ch.animations.retain(|s| !layer(&s.name));
        self.weapon_switch(ch, stock)?;
        self.drop_look_arounds(ch)?;
        self.biggun_idles(ch);

        let us = Body::new(&ch.mesh)?;
        let s = us.rig.to_pawn.scale[0];
        let (hand, off_hand, palm) = (us.arms[0].2, us.arms[1].2, us.palm[0]);
        // The gun sits in our hand as in stock's, sized to the hand about the
        // grip. Stock's gun bone never moves in its hand.
        let mount = them.rig.bind_global[them.arms[0].2]
            .inverse()
            .mul(&them.rig.bind_global[gun]);
        let [x, y, z] = add(RIFLE_OFFSET, scale(RIFLE_GRIP, 1. / s));
        let grip = [-y, z, -x];
        let turn = qnorm(qmul(qconj(TO_STOCK_HAND), mount.q));
        let held = add(mount.t, qrot(mount.q, grip));
        let offset = sub(
            scale(qrot(qconj(TO_STOCK_HAND), held), palm / them.palm[0]),
            qrot(turn, grip),
        );

        self.sidestep_beats(&mut ch.animations, stock, &us, &them);

        let k = us.reach() * s / (them.reach() * them.rig.to_pawn.scale[0]);
        let idle_height = |rig: &Rig<'_>, anims: &[IrAnimSequence]| -> f32 {
            let idle = anims
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("Idle_Rifle"))
                .or_else(|| {
                    anims
                        .iter()
                        .find(|a| a.name.eq_ignore_ascii_case("Idle_Rest"))
                });
            let pts = rig.skin_pawn(&rig.globals_at(idle, 0.0), 1);
            let (_, hi) = super::super::pose::bounds(&pts);
            (hi[2] - super::super::pose::floor_z(&pts)).max(1.0)
        };
        let subj_h = idle_height(&us.rig, &ch.animations);
        let stock_h = idle_height(&them.rig, &stock.animations);
        let h_ratio = subj_h / stock_h.max(1.0);
        let pelv_pair = super::super::verify::find_joint(&us.rig, "pelvis")
            .zip(super::super::verify::find_joint(&them.rig, "pelvis"));
        let skin = Skin::new(&us);
        let (torso, stock_torso) = (Torso::new(&us.rig)?, Torso::new(&them.rig)?);
        let mut solved = Vec::new();
        for (index, seq) in ch.animations.iter().enumerate() {
            let Some(slot) = self.slots.get(&seq.name) else {
                continue;
            };
            // The wheel stays with the seat, not the shoulders: the port has
            // already put these hands on it.
            if seq.name == "Vehicle_Driving" {
                continue;
            }
            let Some(model) = counterpart(&seq.name, slot, stock) else {
                continue;
            };
            let step = if is_gait(&seq.name) {
                step_offset(&us.stride(seq), &them.stride(model))
            } else {
                0.
            };
            let stance = if slot.agent_action == "stock" || stands(&seq.name) {
                let ours = torso.hips(&us.rig, &us.pose(seq, 0.));
                stock_torso.hips(&them.rig, &them.pose(model, 0.)) - ours
            } else {
                0.
            };
            let beats = clock(&seq.name, seq, model, step);
            let chest_turn = mean_angle(beats.iter().enumerate().filter_map(|(f, &at)| {
                let ours = torso.facing(&us.rig, &us.pose(seq, f as f32))?;
                let theirs = stock_torso.facing(&them.rig, &them.pose(model, at))?;
                Some(theirs - ours - stance)
            }));
            let mut keys = Vec::with_capacity(seq.num_frames as usize);
            let mut poles = [None, None];
            let mut swivels = [Swivel::default(), Swivel::default()];
            let probe_step = (seq.num_frames as usize / PROBED_FRAMES).max(1);
            let (mut miss, mut shift) = (0_f32, 0_f32);
            for (f, at) in beats.into_iter().enumerate() {
                let theirs = them.pose(model, at);
                let base = them.shoulders(&theirs);
                let mut locals = us.rig.locals_at(seq, f as f32);
                torso.face(&us.rig, &mut locals, &self.aim_share, stance, chest_turn);
                let own_upper = [0, 1].map(|arm| locals[us.arms[arm].0].0);
                let shoulders = us.shoulders(&fk(&us.rig.parents, &locals));
                let place = |p: V3| add(shoulders, scale(sub(p, base), k));
                let gun_at = them.rig.bone_pawn(&theirs, gun);
                let gun_turn = them.rig.bone_rot_pawn(&theirs, gun);
                let mut socket = place(gun_at);
                // The gun keeps its size, so the knuckles keep their place on
                // it whatever the size of the hand.
                let left_w = them.rig.bone_rot_pawn(&theirs, them.arms[1].2);
                let left_turn = qmul(left_w, TO_STOCK_HAND);
                let knuckles = add(
                    them.rig.bone_pawn(&theirs, them.arms[1].2),
                    qrot(left_w, [them.palm[1] * them.rig.to_pawn.scale[0], 0., 0.]),
                );
                let palm = qrot(left_turn, [0., us.palm[1] * s, 0.]);
                let left = sub(sub(knuckles, gun_at), palm);
                // A hand off the gun moves with the body, as stock's does.
                let free = sub(place(knuckles), palm);
                let [near, gone] = LET_GO_UU;
                let hold = ((gone - len(sub(knuckles, gun_at))) / (gone - near)).clamp(0., 1.);
                let g = fk(&us.rig.parents, &locals);
                let orig_socket = socket;
                if let Some((s_pelvis, r_pelvis)) = pelv_pair {
                    // Keep shoulder-anchored right hand within 5.5% of height of
                    // stock's pelvis-relative hand position so broad/heavy torsos
                    // (e.g. MercJapHeavy) still match UT2004's weapon silhouette.
                    // Applied before the left-arm reach shift so the support hand
                    // is never pulled off the gun.
                    let w_hand = qmul(gun_turn, qconj(turn));
                    let hand_target = sub(socket, qrot(w_hand, scale(offset, s)));
                    let s_pelv = us.rig.bone_pawn(&g, s_pelvis);
                    let r_pelv = them.rig.bone_pawn(&theirs, r_pelvis);
                    let r_rh = them.rig.bone_pawn(&theirs, them.arms[0].2);
                    let pelv_hand = add(s_pelv, scale(sub(r_rh, r_pelv), h_ratio));
                    let drift = sub(hand_target, pelv_hand);
                    let max_drift = 0.055 * subj_h;
                    let drift_len = len(drift);
                    if drift_len > max_drift && drift_len > 1e-4 {
                        let corr = scale(drift, max_drift / drift_len - 1.0);
                        socket = add(socket, corr);
                    }
                }
                let far = sub(us.rig.bone_pawn(&g, us.arms[1].0), add(socket, left));
                let short = hold * (len(far) - us.reach() * s * MAX_STRETCH);
                if short > 0. {
                    socket = add(socket, scale(far, short / len(far)));
                }
                shift = shift.max(len(sub(socket, orig_socket)));
                for arm in 0..2 {
                    let (upper, mid, end) = us.arms[arm];
                    let (_, stock_mid, _) = them.arms[arm];
                    let (turn, target) = if arm == 0 {
                        let w = qmul(gun_turn, qconj(turn));
                        (w, sub(socket, qrot(w, scale(offset, s))))
                    } else {
                        let on_gun = add(socket, left);
                        (left_turn, add(free, scale(sub(on_gun, free), hold)))
                    };
                    reach_with_clavicle(&us.rig, &mut locals, upper, mid, end, target);
                    let g = fk(&us.rig.parents, &locals);
                    let shoulder = us.rig.bone_pawn(&g, upper);
                    let elbow = place(them.rig.bone_pawn(&theirs, stock_mid));
                    let pole = sub(elbow, scale(add(shoulder, target), 0.5));
                    let pole = hold_pole_side(pole, sub(target, shoulder), &mut poles[arm]);
                    miss = miss.max(solve_two_bone_ik_opts(
                        &us.rig,
                        &mut locals,
                        upper,
                        mid,
                        end,
                        target,
                        pole,
                        false,
                    ));
                    hinge_elbow(&us.rig, &mut locals, us.arms[arm], target, pole);
                    let g = fk(&us.rig.parents, &locals);
                    locals[end].0 = pawn_orient_to_local_ue2(&us.rig, &g, end, turn);
                    let reached = sub(us.rig.bone_pawn(&g, end), shoulder);
                    if let Some(axis) = normalize(reached) {
                        let now = us.rig.bone_rot_pawn(&g, upper);
                        let mut own = locals.clone();
                        own[upper].0 = own_upper[arm];
                        let g = fk(&us.rig.parents, &own);
                        swivels[arm].add(now, us.rig.bone_rot_pawn(&g, upper), axis);
                    }
                    if arm == 0 {
                        // The gun goes where the hand got to.
                        socket = add(us.rig.bone_pawn(&g, end), qrot(turn, scale(offset, s)));
                    }
                }
                if f % probe_step == 0 {
                    let g = fk(&us.rig.parents, &locals);
                    let points = us.rig.skin_pawn(&g, 1);
                    let body = Hull::new(&skin, &points);
                    for (arm, swivel) in swivels.iter_mut().enumerate() {
                        let (upper, _, end) = us.arms[arm];
                        let shoulder = us.rig.bone_pawn(&g, upper);
                        let reached = sub(us.rig.bone_pawn(&g, end), shoulder);
                        if let Some(axis) = normalize(reached) {
                            let arm: Vec<V3> = skin.arms[arm].iter().map(|&v| points[v]).collect();
                            swivel.probe(&body, &arm, shoulder, axis);
                        }
                    }
                }
                keys.push(locals);
            }
            let halves = [0, 1].map(|arm: usize| swivels[arm].best_half_angle());
            let steady =
                [0, 1].map(|arm| steady_elbow(&us.rig, &keys, us.arms[arm], loops(&seq.name)));
            for (f, locals) in keys.iter_mut().enumerate() {
                for (arm, &(upper, _, end)) in us.arms.iter().enumerate() {
                    let half = halves[arm] + steady[arm][f];
                    let g = fk(&us.rig.parents, locals);
                    let hand = us.rig.bone_rot_pawn(&g, end);
                    let line = sub(us.rig.bone_pawn(&g, end), us.rig.bone_pawn(&g, upper));
                    let Some(axis) = normalize(line) else {
                        continue;
                    };
                    let [x, y, z] = scale(axis, half.sin());
                    let w = qmul([x, y, z, half.cos()], us.rig.bone_rot_pawn(&g, upper));
                    locals[upper].0 = pawn_orient_to_local_ue2(&us.rig, &g, upper, qnorm(w));
                    let g = fk(&us.rig.parents, locals);
                    locals[end].0 = pawn_orient_to_local_ue2(&us.rig, &g, end, hand);
                }
            }
            solved.push((
                index,
                model.name.clone(),
                [miss, shift, stance, chest_turn],
                keys,
            ));
        }
        let moved: Vec<usize> = us
            .arms
            .iter()
            .flat_map(|&(u, m, e)| [us.rig.parents[u] as usize, u, m, e])
            .chain(torso.bones())
            .collect();

        for (index, clip, [max_miss_uu, max_gun_shift_uu, stance_deg, chest_turn_deg], keys) in
            solved
        {
            let seq = &mut ch.animations[index];
            for &bone in &moved {
                let mut track = IrBoneTrack::new(bone);
                track.times = (0..keys.len()).map(|f| f as f32 / seq.rate).collect();
                track.rotations = keys.iter().map(|k| qnorm(k[bone].0)).collect();
                track.translations = keys.iter().map(|k| k[bone].1).collect();
                match seq.tracks.iter_mut().find(|t| t.bone == bone) {
                    Some(t) => *t = track,
                    None => seq.tracks.push(track),
                }
            }
            if let Some(slot) = self.slots.get_mut(&seq.name) {
                slot.stock_arms = Some(StockArms {
                    clip,
                    stance_deg,
                    chest_turn_deg,
                    spin: spin(&us.rig, stance_deg),
                    max_miss_uu,
                    max_gun_shift_uu,
                });
            }
        }
        self.stock_held = true;

        // UT2004 hangs the second of two assault rifles straight from the left
        // hand bone, so that name has to answer with stock's axes.
        let off_palm = them.palm[1] * them.rig.to_pawn.scale[0] / s;
        let off_turn = qconj(TO_STOCK_HAND);
        let off_at = sub([0., us.palm[1], 0.], qrot(off_turn, [off_palm, 0., 0.]));
        for (socket, tag, hand, turn, at, rot) in [
            (
                "ut_righthand",
                "righthand",
                hand,
                turn,
                offset,
                Some((128, 64, 64)),
            ),
            (
                "ut_lefthand",
                "Bip01 L Hand",
                off_hand,
                off_turn,
                off_at,
                None,
            ),
        ] {
            let i = ch
                .skeleton
                .bone_index(socket)
                .unwrap_or_else(|| ch.skeleton.add_bone(IrBone::new(socket, hand as i32)));
            let bone = &mut ch.skeleton.bones[i];
            bone.parent = hand as i32;
            bone.bind_rotation = turn;
            bone.bind_translation = at;
            tags.retain(|t| !t.tag.eq_ignore_ascii_case(tag));
            tags.push(AttachTag {
                tag: tag.into(),
                bone: socket.into(),
                rot,
            });
        }
        ch.sync_mesh_skeleton();
        Ok(())
    }

    /// Unreal II takes four seconds to change guns; UT2004 has the new one up
    /// in half a second, so the arms would still be busy long after.
    fn weapon_switch(&mut self, ch: &mut IrCharacter, stock: &IrCharacter) -> Result<()> {
        const NAME: &str = "Weapon_Switch";
        let find = |anims: &[IrAnimSequence], n: &str| {
            anims
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(n))
                .cloned()
        };
        let (Some(model), Some(idle)) = (
            find(&stock.animations, NAME),
            find(&ch.animations, "Idle_Rifle"),
        ) else {
            return Ok(());
        };
        let rig = Rig::new(&ch.mesh);
        let keys = vec![rig.locals_at(&idle, 0.); model.num_frames.max(1) as usize];
        let mut seq = IrAnimSequence::new(NAME);
        seq.rate = model.rate;
        let seq = clip_from_keys(&seq, &keys, rig.parents.len());
        let mut info = self
            .slots
            .get("Idle_Rifle")
            .ok_or_else(|| ParseError::MissingExport {
                name: "Idle_Rifle".into(),
            })?
            .clone();
        info.agent = stock.name.clone();
        info.playback.clear();
        info.source_clip = format!("{}.{NAME}", stock.name);
        info.agent_action = "stock".into();
        info.start_frame = 0;
        info.start_frame_exact = 0.;
        info.rate = seq.rate;
        info.duration_s = seq.num_frames as f32 / seq.rate;
        info.deviation = true;
        info.reason = Some("UT2004 changes guns in half a second, Unreal II in four".into());
        self.slots.insert(NAME.into(), info);
        ch.animations.retain(|s| !s.name.eq_ignore_ascii_case(NAME));
        ch.animations.push(seq);
        Ok(())
    }

    /// Leave out the waits that swing the shoulders away from the gun.
    fn drop_look_arounds(&mut self, ch: &mut IrCharacter) -> Result<()> {
        let us = Body::new(&ch.mesh)?;
        let torso = Torso::new(&us.rig)?;
        let swings = |seq: &IrAnimSequence| {
            let yaws: Vec<f32> = (0..seq.num_frames)
                .filter_map(|f| torso.facing(&us.rig, &us.pose(seq, f as f32)))
                .collect();
            let mean = mean_angle(yaws.iter().copied());
            let off = yaws
                .iter()
                .map(|y| (y - mean + 540.).rem_euclid(360.) - 180.);
            let (lo, hi) = off.fold((0_f32, 0_f32), |(lo, hi), d| (lo.min(d), hi.max(d)));
            hi - lo > WAIT_SWING
        };
        let dropped: Vec<String> = ch
            .animations
            .iter()
            .filter(|s| s.name.starts_with("U2_Idle") && swings(s))
            .map(|s| s.name.clone())
            .collect();
        self.slots.retain(|name, _| !dropped.contains(name));
        ch.animations.retain(|s| !dropped.contains(&s.name));
        Ok(())
    }

    /// Skaarj wait the same way whatever they carry, but stock holds a big
    /// gun differently, so each of those waits needs a second set of arms.
    fn biggun_idles(&mut self, ch: &mut IrCharacter) {
        for i in 1..=5 {
            let (from, to) = (format!("U2_Idle{i}"), format!("U2_BiggunIdle{i}"));
            if self.slots.contains_key(&to) {
                continue;
            }
            let (Some(slot), Some(seq)) = (
                self.slots.get(&from).cloned(),
                ch.animations.iter().find(|s| s.name == from).cloned(),
            ) else {
                continue;
            };
            self.slots.insert(to.clone(), slot);
            ch.animations.push(IrAnimSequence { name: to, ..seq });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skin_keeps_extra_roots_and_invalid_influences_outside_the_arms() {
        use crate::ir::{IrInfluence, IrSkeletalMesh, IrVertex};

        let mut mesh = IrSkeletalMesh::new("test");
        for (i, parent) in [-1, 0, 1, 2, 0, 4, 5, -1].into_iter().enumerate() {
            mesh.skeleton
                .add_bone(IrBone::new(format!("bone{i}"), parent));
        }
        for bone in [7, 0, 8, 2] {
            let mut v = IrVertex::new([0.; 3], [0.; 2]);
            v.influences.push(IrInfluence { bone, weight: 1. });
            mesh.vertices.push(v);
        }
        mesh.indices = vec![0, 1, 2, 0, 1, 3];
        let skin = Skin::new(&Body {
            rig: Rig::new(&mesh),
            arms: [(1, 2, 3), (4, 5, 6)],
            feet: [0; 2],
            palm: [0.; 2],
        });
        assert_eq!(skin.body, [[0, 1, 2]]);
    }
}
