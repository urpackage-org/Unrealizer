// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Play the original agent in seconds against a read-back of the actual PSA.
//! No rotated, trimmed, retimed or reparented tracks feed the reference.
use std::collections::BTreeSet;

use super::*;
use crate::ir::IrSkeletalMesh;
use crate::ut2004_port::pose::{len, qrot};

#[derive(Clone, Serialize)]
pub(super) struct Playback {
    pub bone_frames: String,
    pub source_fps: f32,
    pub script_fps: f32,
    pub child_fps: f32,
    pub gal_rate: f32,
    pub multiplier: f32,
    pub start_frame: f32,
    pub frames: f32,
    pub looping: bool,
    pub child_script: bool,
}

impl Slot {
    pub(super) fn first_playback(&self) -> Result<&Playback> {
        self.playback.first().ok_or_else(|| {
            ParseError::EmptyAsset(format!("missing playback for {}", self.agent_action))
        })
    }
}

// Stock fallback is intentional only for these gaps in the supported agents.
// In particular, a missing locomotion or fire action must not pass as a hit.
fn allowed_deviation(agent: &str, aida: bool, name: &str, slot: &Slot) -> bool {
    if !slot.playback.is_empty() {
        return false;
    }
    match slot.agent_action.as_str() {
        "U2_HitRagdoll" => matches!(name, "HitF" | "HitB" | "HitL" | "HitR" | "Hit_Head"),
        "stock" => {
            // Aida keeps her own character idles and gestures even with a donor.
            let story = agent.eq_ignore_ascii_case("Aida.gem");
            let merc = agent.eq_ignore_ascii_case("MercFemAnimsAgent.gem");
            let heavy = agent.eq_ignore_ascii_case("HeavyArmorAnimsAgent.gem");
            let skaarj = agent.eq_ignore_ascii_case("SkaarjAnimsAgent.gem");
            match name {
                // Weapon_Switch runs on UT2004's clock with stock's arms.
                "Vehicle_Driving" | "Weapon_Switch" => true,
                _ if stock_step(name) => true,
                // Only stock's women have these. No Unreal II agent does.
                "SlideB" | "SlideF" | "SlideL" | "SlideR" | "idle_taunt01" => true,
                "AssSmack" | "PThrust" | "Specific_1" | "ThroatCut" => aida || !skaarj,
                "Idle_Character01" | "Idle_Character02" | "gesture_cheer" => aida,
                "Idle_Character03" => aida || merc || heavy || skaarj,
                "gesture_beckon" => aida || heavy || skaarj,
                "gesture_halt" => aida || heavy,
                "gesture_point" => aida || heavy || skaarj,
                "Gesture_Taunt01" => !aida && merc,
                "Gesture_Taunt02" => !aida && (merc || heavy),
                "Gesture_Taunt03" => !aida && skaarj,
                "idle_chat" => aida || merc,
                "SwimB" | "SwimF" | "SwimL" | "SwimR" | "Swim_Tread" => story || merc,
                "DeathL" => story || skaarj,
                "Biggun_Burst" | "Crouch_Burst" | "Rifle_Burst" => story,
                "Biggun_Aimed" | "CrouchB" | "CrouchF" | "Crouch_Aimed" | "DeathB" | "DeathF"
                | "DeathR" | "DodgeB" | "DodgeF" | "DodgeL" | "DodgeR" | "DoubleJumpB"
                | "DoubleJumpF" | "DoubleJumpL" | "DoubleJumpR" | "JumpB_Land" | "JumpB_Mid"
                | "JumpB_Takeoff" | "JumpF_Land" | "JumpF_Mid" | "JumpF_Takeoff" | "Jump_Land"
                | "Jump_Mid" | "Jump_Takeoff" | "Rifle_Aimed" | "WallDodgeB" | "WallDodgeF"
                | "WallDodgeL" | "WallDodgeR" => story,
                _ => false,
            }
        }
        _ => false,
    }
}

impl Playback {
    fn fps(&self) -> f32 {
        self.script_fps * self.gal_rate * self.multiplier
    }

    fn period(&self, seq: &IrAnimSequence) -> f32 {
        let n = seq.num_frames as f32;
        if self.looping && n > 1. && self.frames == n - 1. {
            n - 1.
        } else {
            n
        }
    }

    fn duration(&self, seq: &IrAnimSequence) -> f32 {
        let frames = if self.looping {
            self.period(seq)
        } else if self.fps() < 0. {
            self.start_frame.floor() + 1.
        } else {
            seq.num_frames as f32 - self.start_frame.floor()
        };
        let count = if self.child_script && !self.looping && self.frames >= 1. {
            frames.min((self.frames * self.multiplier.abs()).ceil())
        } else {
            frames
        };
        count / self.fps().abs()
    }

    fn pose(&self, rig: &Rig<'_>, seq: &IrAnimSequence, seconds: f32) -> Result<Pose> {
        let mut f = self.start_frame + seconds * self.fps();
        if (f - f.round()).abs() < 1e-4 {
            f = f.round();
        }
        if self.looping {
            let n = self.period(seq);
            if n < 1. {
                return Err(ParseError::EmptyAsset(format!("empty loop {}", seq.name)));
            }
            f = f.rem_euclid(n);
            if f > n - 1. {
                let a = rig.locals_at(seq, n - 1.);
                let b = rig.locals_at(seq, 0.);
                return Ok(a
                    .into_iter()
                    .zip(b)
                    .map(|(a, b)| mix(a, b, f - (n - 1.)))
                    .collect());
            }
        }
        Ok(rig.locals_at(seq, f))
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub(super) struct Measurement {
    frames: i32,
    joints: usize,
    effective_fps: f32,
    duration_s: f32,
    reference_duration_s: f32,
    reference_frames: i32,
    position_tolerance_uu: f32,
    rotation_tolerance_deg: f32,
    duration_tolerance_frames: f32,
    max_position_error_uu: f32,
    mean_position_error_uu: f64,
    max_rotation_error_deg: f32,
    mean_rotation_error_deg: f64,
    pub(super) passed: bool,
}

pub(super) struct Reference {
    agent: String,
    mesh: IrSkeletalMesh,
    source: BTreeMap<String, IrAnimSequence>,
    mask: Vec<f32>,
    lifted: BTreeSet<String>,
}

impl Reference {
    pub fn capture(b: &Baker<'_>) -> Result<Self> {
        let mut source = BTreeMap::new();
        for part in b.clips.values().flat_map(|(_, s)| &s.playback) {
            if !source.contains_key(&part.bone_frames) {
                let seq = b
                    .source
                    .iter()
                    .find(|s| s.name == part.bone_frames)
                    .ok_or_else(|| ParseError::MissingExport {
                        name: part.bone_frames.clone(),
                    })?;
                source.insert(seq.name.clone(), seq.clone());
            }
        }
        let mut mesh = IrSkeletalMesh::new("source");
        mesh.skeleton = b.rig.mesh.skeleton.clone();
        let spine = b
            .rig
            .bone("Bip01 Spine1")
            .ok_or_else(|| ParseError::MissingExport {
                name: "Bip01 Spine1".into(),
            })?;
        Ok(Self {
            agent: b.agent.into(),
            mesh,
            source,
            mask: b.upper_mask(spine),
            lifted: BTreeSet::new(),
        })
    }

    /// Follow the scale the port baked into its geometry.
    pub fn rescale(&mut self, k: f32) {
        rescale_bones(&mut self.mesh.skeleton, self.source.values_mut(), k);
    }

    /// Follow a clip moved onto another floor, once per source clip.
    pub fn lift(&mut self, rig: &Rig<'_>, slot: &Slot, lift: f32) {
        for part in &slot.playback {
            if self.lifted.insert(part.bone_frames.clone()) {
                if let Some(seq) = self.source.get_mut(&part.bone_frames) {
                    lift_root(rig, seq, lift);
                }
            }
        }
    }

    fn sequence(&self, p: &Playback) -> Result<&IrAnimSequence> {
        let seq = self
            .source
            .get(&p.bone_frames)
            .ok_or_else(|| ParseError::MissingExport {
                name: p.bone_frames.clone(),
            })?;
        if seq.num_frames <= 0
            || !seq.rate.is_finite()
            || seq.rate <= 0.
            || !p.fps().is_finite()
            || p.fps() == 0.
        {
            return Err(ParseError::Unsupported(format!(
                "invalid Golem clock for {}",
                seq.name
            )));
        }
        Ok(seq)
    }

    fn duration(&self, slot: &Slot) -> Result<f32> {
        let p = slot.first_playback()?;
        if let Some(env) = slot.envelope {
            if !slot.layered {
                return Ok(env.blend_in_s + env.hold_s + env.blend_out_s);
            }
            let seq = self.sequence(p)?;
            let fps = p.fps().abs();
            return Ok((env.blend_in_s * fps).ceil() / fps + p.duration(seq).min(p.frames / fps));
        }
        slot.playback
            .iter()
            .map(|p| Ok(p.duration(self.sequence(p)?)))
            .sum()
    }

    fn evaluate(
        &self,
        rig: &Rig<'_>,
        slot: &Slot,
        base: Option<&Pose>,
        t: f32,
        rate: f32,
    ) -> Result<Pose> {
        let mut part = slot.first_playback()?;
        let mut seq = self.sequence(part)?;
        let mut elapsed = t;
        let mut weight = 1.;
        if let Some(env) = slot.envelope {
            if env.blend_in_s > 0. {
                weight = (t / env.blend_in_s).min(1.);
            }
            if slot.layered {
                // Fire starts on the first grid point after the lead.
                let fps = part.fps().abs();
                elapsed = (t - (env.blend_in_s * fps).ceil() / fps).max(0.);
            } else {
                elapsed = 0.;
                // The final exit key must already be back at the base.
                if env.blend_out_s > 0. && t >= env.blend_in_s + env.hold_s {
                    weight =
                        ((self.duration(slot)? - t - 1. / rate) / env.blend_out_s).clamp(0., 1.);
                }
            }
        }
        for next in slot.playback.iter().skip(1) {
            let duration = part.duration(seq);
            if elapsed + 1e-6 < duration {
                break;
            }
            elapsed = (elapsed - duration).max(0.);
            part = next;
            seq = self.sequence(part)?;
        }
        let mut pose = part.pose(rig, seq, elapsed)?;
        if let Some(base) = base {
            for (i, local) in pose.iter_mut().enumerate() {
                let alpha = if slot.layered {
                    self.mask[i] * weight
                } else {
                    weight
                };
                *local = mix(base[i], *local, alpha);
            }
        }
        Ok(pose)
    }

    pub fn measure(&self, psa: &[u8], slots: &mut BTreeMap<String, Slot>) -> Result<()> {
        // The general-purpose PSA reader repairs invalid rates and skips empty clips.
        // Inspect the serialized clocks before those recovery paths can hide errors.
        for (name, frames, rate) in crate::assets::psk::inspect_psa(psa)?.sequences {
            if frames <= 0 || !rate.is_finite() || rate <= 0.001 {
                return Err(ParseError::Unsupported(format!(
                    "invalid PSA clock for {name}: {frames} frames at {rate} fps"
                )));
            }
        }
        let (skeleton, sequences) = crate::assets::psk::read_psa(psa, None)?;
        let mut mesh = IrSkeletalMesh::new("readback");
        mesh.skeleton = skeleton;
        let src = Rig::new(&self.mesh);
        let dst = Rig::new(&mesh);
        // The reparent preserves indices. New attach leaves have no U2 counterpart.
        for (i, bone) in self.mesh.skeleton.bones.iter().enumerate() {
            let actual = mesh
                .skeleton
                .bones
                .get(i)
                .ok_or_else(|| ParseError::MissingExport {
                    name: bone.name.clone(),
                })?;
            let parent = if ["Bip01 L Thigh", "Bip01 R Thigh"]
                .iter()
                .any(|n| bone.name.eq_ignore_ascii_case(n))
            {
                src.bone("Bip01 Pelvis")
                    .ok_or_else(|| ParseError::MissingExport {
                        name: "Bip01 Pelvis".into(),
                    })? as i32
            } else {
                bone.parent
            };
            let a = &src.bind_global[i];
            let b = &dst.bind_global[i];
            let [x, y, z, w] = qmul(qconj(a.q), b.q);
            let angle = (2. * len([x, y, z]).atan2(w.abs())).to_degrees();
            if actual.name != bone.name
                || actual.parent != parent
                || !(len(sub(a.t, b.t)) < 0.001 && angle < 0.01)
            {
                return Err(ParseError::Unsupported(format!(
                    "PSA hierarchy or bind mismatch at {}",
                    bone.name
                )));
            }
        }
        let aida = slots
            .get("Idle_Rest")
            .is_some_and(|s| s.agent.eq_ignore_ascii_case("Aida.gem"));
        // Behind a gun the chest turns and the arms are stock's. The hips, the
        // waist and the legs stay Unreal II's own.
        let mut chest = vec![false; src.parents.len()];
        for (i, &p) in src.parents.iter().enumerate() {
            let name = &self.mesh.skeleton.bones[i].name;
            chest[i] = !name.ends_with(" Thigh")
                && (name.eq_ignore_ascii_case("Bip01 Spine1")
                    || (0..i as i32).contains(&p) && chest[p as usize]);
        }
        let mut results = Vec::new();
        for (name, slot) in slots.iter() {
            if slot.deviation {
                let reason = slot.reason.as_deref().unwrap_or_default();
                if reason.trim().is_empty() || !allowed_deviation(&self.agent, aida, name, slot) {
                    return Err(ParseError::Unsupported(format!(
                        "unexpected Golem deviation {name}: {reason}"
                    )));
                }
                tracing::info!(slot = %name, %reason, "skipping Golem parity");
                continue;
            }
            let seq = sequences
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| ParseError::MissingExport { name: name.clone() })?;
            let base = slot
                .base
                .as_ref()
                .map(|b| {
                    let base = slots
                        .get(b)
                        .ok_or_else(|| ParseError::MissingExport { name: b.clone() })?;
                    self.evaluate(&src, base, None, 0., seq.rate)
                })
                .transpose()?;
            let duration = self.duration(slot)?;
            if !duration.is_finite() || duration <= 0. || src.parents.is_empty() {
                return Err(ParseError::Unsupported(format!(
                    "invalid Golem reference for {name}"
                )));
            }
            let spin = slot.stock_arms.as_ref().map(|s| s.spin);
            let mut m = Measurement {
                frames: seq.num_frames,
                joints: chest.iter().filter(|&&c| !c || spin.is_none()).count(),
                effective_fps: seq.rate,
                duration_s: seq.num_frames as f32 / seq.rate,
                reference_duration_s: duration,
                reference_frames: (duration * seq.rate).round() as i32,
                duration_tolerance_frames: 0.5,
                position_tolerance_uu: 0.001,
                rotation_tolerance_deg: if slot.envelope.is_some() { 0.5 } else { 0.01 },
                ..Default::default()
            };
            for frame in 0..seq.num_frames {
                let t = frame as f32 / seq.rate;
                let expected = fk(
                    &src.parents,
                    &self.evaluate(&src, slot, base.as_ref(), t, seq.rate)?,
                );
                let actual = dst.globals_at(Some(seq), frame as f32);
                for ((a, b), &chest) in expected.iter().zip(actual).zip(&chest) {
                    if chest && spin.is_some() {
                        continue;
                    }
                    let turn = spin.unwrap_or([0., 0., 0., 1.]);
                    let pos = len(sub(qrot(turn, a.t), b.t));
                    let [x, y, z, w] = qmul(qconj(qmul(turn, a.q)), b.q);
                    let rot = (2. * len([x, y, z]).atan2(w.abs())).to_degrees();
                    if !pos.is_finite() || !rot.is_finite() {
                        return Err(ParseError::Unsupported(format!(
                            "non-finite Golem pose in {name} at {frame}"
                        )));
                    }
                    m.max_position_error_uu = m.max_position_error_uu.max(pos);
                    m.max_rotation_error_deg = m.max_rotation_error_deg.max(rot);
                    m.mean_position_error_uu += f64::from(pos);
                    m.mean_rotation_error_deg += f64::from(rot);
                }
            }
            let count = f64::from(m.frames) * m.joints as f64;
            m.mean_position_error_uu /= count;
            m.mean_rotation_error_deg /= count;
            m.passed = seq.rate == slot.rate
                && m.frames == m.reference_frames
                && (duration * seq.rate - m.frames as f32).abs() <= m.duration_tolerance_frames
                && m.max_position_error_uu < m.position_tolerance_uu
                && m.max_rotation_error_deg < m.rotation_tolerance_deg;
            results.push((name.clone(), m));
        }
        for (name, m) in results {
            slots
                .get_mut(&name)
                .ok_or(ParseError::MissingExport { name })?
                .parity = Some(m);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{IrBone, IrBoneTrack};

    #[test]
    fn golden_midpoint_and_loop_seam_rotate_a_translated_child() {
        let mut mesh = IrSkeletalMesh::new("golden");
        mesh.skeleton.add_bone(IrBone::new("root", -1));
        let mut child = IrBone::new("child", 0);
        child.bind_translation = [2., 0., 0.];
        mesh.skeleton.add_bone(child);
        let rig = Rig::new(&mesh);
        let mut seq = IrAnimSequence::new("turn");
        seq.num_frames = 2;
        seq.rate = 2.;
        let mut track = IrBoneTrack::new(0);
        track.times = vec![0., 0.5];
        track.translations = vec![[0.; 3], [4., 0., 0.]];
        let h = std::f32::consts::FRAC_1_SQRT_2;
        track.rotations = vec![[0., 0., 0., 1.], [0., 0., h, h]];
        seq.tracks.push(track);
        let p = Playback {
            bone_frames: seq.name.clone(),
            source_fps: 2.,
            script_fps: 4.,
            child_fps: 2.,
            gal_rate: 0.5,
            multiplier: 1.,
            start_frame: 0.,
            frames: 2.,
            looping: true,
            child_script: false,
        };
        // Halfway through a 90-degree turn, the root has moved two units.
        // The child's two-unit arm adds sqrt(2) along each horizontal axis.
        let r = std::f32::consts::SQRT_2;
        for (t, expected) in [
            (0., [2., 0., 0.]),
            (0.25, [2. + r, r, 0.]),
            (0.5, [4., 2., 0.]),
            (0.75, [2. + r, r, 0.]),
            (1., [2., 0., 0.]),
        ] {
            let pose = p.pose(&rig, &seq, t).unwrap();
            let world = fk(&rig.parents, &pose);
            assert!(len(sub(world[1].t, expected)) < 1e-5, "{t}");
        }
        seq.num_frames = 0;
        assert!(p.pose(&rig, &seq, 0.).is_err());
    }
}
