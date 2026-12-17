// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Play the original agent in seconds against a read-back of the actual PSA.
//! No rotated, trimmed, retimed or reparented tracks feed the reference.
use super::*;
use crate::ir::IrSkeletalMesh;
use crate::ut2004_port::pose::len;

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

    fn pose(&self, rig: &Rig<'_>, seq: &IrAnimSequence, seconds: f32) -> Pose {
        let mut f = self.start_frame + seconds * self.fps();
        if (f - f.round()).abs() < 1e-4 {
            f = f.round();
        }
        if self.looping {
            let n = self.period(seq);
            f = f.rem_euclid(n);
            if f > n - 1. {
                let a = rig.locals_at(seq, n - 1.);
                let b = rig.locals_at(seq, 0.);
                return a
                    .into_iter()
                    .zip(b)
                    .map(|(a, b)| mix(a, b, f - (n - 1.)))
                    .collect();
            }
        }
        rig.locals_at(seq, f)
    }
}

#[derive(Clone, Default, Serialize)]
pub(super) struct Measurement {
    frames: i32,
    joints: usize,
    effective_fps: f32,
    duration_s: f32,
    reference_duration_s: f32,
    max_position_error_uu: f32,
    mean_position_error_uu: f64,
    max_rotation_error_deg: f32,
    mean_rotation_error_deg: f64,
    pub(super) passed: bool,
}

pub(super) struct Reference {
    mesh: IrSkeletalMesh,
    source: BTreeMap<String, IrAnimSequence>,
    mask: Vec<f32>,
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
            mesh,
            source,
            mask: b.upper_mask(spine),
        })
    }

    fn duration(&self, slot: &Slot) -> f32 {
        if let Some(env) = slot.envelope {
            if !slot.layered {
                return env.blend_in_s + env.hold_s + env.blend_out_s;
            }
            let p = &slot.playback[0];
            let fps = p.fps().abs();
            return (env.blend_in_s * fps).ceil() / fps
                + p.duration(&self.source[&p.bone_frames]).min(p.frames / fps);
        }
        slot.playback
            .iter()
            .map(|p| p.duration(&self.source[&p.bone_frames]))
            .sum()
    }

    fn evaluate(&self, rig: &Rig<'_>, slot: &Slot, base: Option<&Pose>, t: f32) -> Pose {
        let mut elapsed = t;
        let mut weight = 1.;
        if let Some(env) = slot.envelope {
            if env.blend_in_s > 0. {
                weight = (t / env.blend_in_s).min(1.);
            }
            if slot.layered {
                // Fire starts on the first grid point after the lead.
                let fps = slot.playback[0].fps().abs();
                elapsed = (t - (env.blend_in_s * fps).ceil() / fps).max(0.);
            } else {
                elapsed = 0.;
                // The final exit key must already be back at the base.
                if env.blend_out_s > 0. && t >= env.blend_in_s + env.hold_s {
                    weight = ((self.duration(slot) - t - 1. / 30.) / env.blend_out_s).clamp(0., 1.);
                }
            }
        }
        let mut part = &slot.playback[0];
        for next in &slot.playback[1..] {
            let duration = part.duration(&self.source[&part.bone_frames]);
            if elapsed + 1e-6 < duration {
                break;
            }
            elapsed = (elapsed - duration).max(0.);
            part = next;
        }
        let mut pose = part.pose(rig, &self.source[&part.bone_frames], elapsed);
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
        pose
    }

    pub fn measure(&self, psa: &[u8], slots: &mut BTreeMap<String, Slot>) -> Result<()> {
        let (skeleton, sequences) = crate::assets::psk::read_psa(psa, None)?;
        let mut mesh = IrSkeletalMesh::new("readback");
        mesh.skeleton = skeleton;
        let src = Rig::new(&self.mesh);
        let dst = Rig::new(&mesh);
        // The reparent preserves indices. New attach leaves have no U2 counterpart.
        for (i, bone) in self.mesh.skeleton.bones.iter().enumerate() {
            if mesh
                .skeleton
                .bones
                .get(i)
                .is_none_or(|b| b.name != bone.name)
            {
                return Err(ParseError::Unsupported(format!(
                    "PSA joint mismatch at {}",
                    bone.name
                )));
            }
        }
        let mut results = Vec::new();
        for (name, slot) in slots.iter() {
            if slot.deviation {
                continue;
            }
            let seq = sequences
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| ParseError::MissingExport { name: name.clone() })?;
            let base = slot
                .base
                .as_ref()
                .map(|b| self.evaluate(&src, &slots[b], None, 0.));
            let mut m = Measurement {
                frames: seq.num_frames,
                joints: src.parents.len(),
                effective_fps: seq.rate,
                duration_s: seq.num_frames as f32 / seq.rate,
                reference_duration_s: self.duration(slot),
                ..Default::default()
            };
            for frame in 0..seq.num_frames {
                let t = frame as f32 / seq.rate;
                let expected = fk(&src.parents, &self.evaluate(&src, slot, base.as_ref(), t));
                let actual = dst.globals_at(Some(seq), frame as f32);
                for (a, b) in expected.iter().zip(actual) {
                    let pos = len(sub(a.t, b.t));
                    let [x, y, z, w] = qmul(qconj(a.q), b.q);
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
            m.passed = (m.duration_s - m.reference_duration_s).abs() < 1e-4
                && m.max_position_error_uu < 0.001
                && m.max_rotation_error_deg < if slot.envelope.is_some() { 0.5 } else { 0.01 };
            results.push((name.clone(), m));
        }
        for (name, m) in results {
            slots.get_mut(&name).unwrap().parity = Some(m);
        }
        Ok(())
    }
}
