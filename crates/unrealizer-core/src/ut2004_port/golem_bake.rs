// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Bake fixed xPawn states from the healthy, standing branches of Golem GAL.
//! The agent supplies the clock and child offset. The animation package's
//! ApplyBoneFrames links that child to the actual (often differently named) IR clip.

mod reparent;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::motion::{clip_from_keys, delta_retarget, DeltaMode};
use super::pose::{add, fk, qconj, qmul, qslerp, scale, sub, Rig, Q, V3};
use super::{PortOptions, PortOutput};
use crate::assets::golem::GolemFile;
use crate::assets::golem_agent::{
    gal_actions, read_gem_agent, read_gem_scripts, resolve_actions, GalAction, GemValue,
    ResolvedItem, ResolvedScript,
};
use crate::error::{ParseError, Result};
use crate::ir::{IrAnimNotify, IrAnimSequence, IrCharacter};

#[derive(Serialize)]
pub(super) struct BakeReport {
    agent: String,
    slots: BTreeMap<String, Slot>,
    reparent: reparent::Audit,
}

#[derive(Serialize, Clone)]
struct Slot {
    source_clip: String,
    agent_action: String,
    start_frame: usize,
    rate: f32,
    reversed: bool,
    envelope: Option<Envelope>,
    deviation: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

#[derive(Clone, Copy, Serialize)]
struct Envelope {
    blend_in_s: f32,
    hold_s: f32,
    blend_out_s: f32,
}

impl BakeReport {
    pub(super) fn fill_missing(&mut self, ch: &mut IrCharacter, stock: &IrCharacter) -> Result<()> {
        let rig = Rig::new(&ch.mesh);
        let donor = Rig::new(&stock.mesh);
        let idle = |s: &&IrAnimSequence| s.name.eq_ignore_ascii_case("Idle_Rifle");
        let base = ch.animations.iter().find(idle).cloned();
        let reference = stock.animations.iter().find(idle);
        for src in &stock.animations {
            if ch
                .animations
                .iter()
                .any(|s| s.name.eq_ignore_ascii_case(&src.name))
            {
                continue;
            }
            let fill = delta_retarget(
                &rig,
                base.as_ref(),
                &donor,
                reference,
                src,
                DeltaMode::MissingSlot,
            )
            .ok_or_else(|| {
                ParseError::Unsupported(format!(
                    "cannot map missing slot {} from {}",
                    src.name, stock.name
                ))
            })?;
            self.slots.insert(
                src.name.clone(),
                Slot {
                    source_clip: format!("{}.{}", stock.name, src.name),
                    agent_action: "stock".into(),
                    start_frame: 0,
                    rate: src.rate,
                    reversed: false,
                    envelope: None,
                    deviation: true,
                    reason: Some("No corresponding Unreal II action"),
                },
            );
            ch.animations.push(fill.seq);
        }
        Ok(())
    }
}

fn scripts(bytes: &[u8]) -> Result<Vec<ResolvedScript>> {
    let tables = read_gem_scripts(bytes)?
        .ok_or_else(|| ParseError::EmptyAsset("missing GemScripts".into()))?;
    Ok(resolve_actions(&tables))
}

/// Stage an Unreal II character without the legacy alias, IK or clip calibration passes.
pub fn port(
    source: &Path,
    asset: Option<&str>,
    extras: &[PathBuf],
    mut opts: PortOptions,
) -> Result<PortOutput> {
    let raw = std::fs::read(source)?;
    let mut paths = extras.to_vec();
    let (agent, gal, actions) = if let Some(gal) = read_gem_agent(&raw)? {
        (source.to_owned(), gal, scripts(&raw)?)
    } else {
        let imports = GolemFile::parse(&raw)?.imported_by_class("GemScripts");
        let family = [
            ("ArmorAnimsScripts", "ArmorAnims"),
            ("HeavyArmorAnimsScripts", "HeavyArmorAnims"),
            ("MercFem", "MercFemAnims"),
            ("SkaarjAnimScripts", "SkaarjAnims"),
        ]
        .into_iter()
        .find_map(|(import, family)| {
            imports
                .iter()
                .any(|n| n.eq_ignore_ascii_case(import))
                .then_some(family)
        })
        .ok_or_else(|| ParseError::Unsupported(format!("no known Golem agent for {imports:?}")))?;
        let file = format!("{family}.gem");
        let anim = if let Some(path) = extras
            .iter()
            .find(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(&file)))
        {
            path.clone()
        } else {
            let dir = source
                .canonicalize()?
                .parent()
                .unwrap_or(Path::new("."))
                .to_owned();
            let local = dir.join(&file);
            let path = if local.is_file() {
                local
            } else {
                dir.join("../Biped").join(&file)
            };
            paths.push(path.clone());
            path
        };
        let agent = anim.with_file_name(format!("{family}Agent.gem"));
        let bytes = std::fs::read(&agent)?;
        let gal = read_gem_agent(&bytes)?
            .ok_or_else(|| ParseError::EmptyAsset(agent.display().to_string()))?;
        let mut actions = scripts(&bytes)?;
        actions.extend(scripts(&std::fs::read(anim)?)?);
        (agent, gal, actions)
    };
    let mut bundle = super::adapters::load_golem_source(source, asset, &paths, false)?;
    let ch = &mut bundle.closure.character;
    if opts.name.is_empty() {
        opts.name.clone_from(&ch.name);
    }
    let agent = agent
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    // The reader maps Golem forward to +Y. UT2004 advances the pawn
    // along +X. Apply the basis change only via #exec MESH ORIGIN.
    ch.mesh.legacy_placement = Some(crate::ir::mesh::LegacyMeshPlacement {
        origin: [0.; 3],
        rotation: [0, -16384, 0],
        scale: [1.; 3],
    });
    let mut baker = Baker {
        skaarj: agent.eq_ignore_ascii_case("SkaarjAnimsAgent.gem"),
        rig: Rig::new(&ch.mesh),
        source: &ch.animations,
        gal: gal_actions(&gal),
        actions,
        clips: BTreeMap::new(),
    };
    baker.build(agent.eq_ignore_ascii_case("MercFemAnimsAgent.gem"))?;
    let mut slots = BTreeMap::new();
    for (name, (seq, info)) in baker.clips {
        slots.insert(name, info);
        ch.animations.push(seq);
    }
    let reparent = reparent::reparent(&mut ch.skeleton, &mut ch.animations)?;
    ch.sync_mesh_skeleton();
    bundle.notes.push(format!(
        "Baked {} slots from {agent} and moved thighs outside the fire channel",
        slots.len()
    ));
    super::port::stage(
        bundle,
        Some(BakeReport {
            agent,
            slots,
            reparent,
        }),
        &opts,
    )
}

type Clip = (IrAnimSequence, Slot);

struct Baker<'a> {
    skaarj: bool,
    rig: Rig<'a>,
    source: &'a [IrAnimSequence],
    gal: Vec<GalAction<'a>>,
    actions: Vec<ResolvedScript>,
    clips: BTreeMap<String, Clip>,
}

fn number(item: &ResolvedItem, name: &str, default: f32) -> f32 {
    match item.params.get(name).and_then(|v| v.first()) {
        Some(GemValue::Float(x)) => *x,
        _ => default,
    }
}

// The reader expands every populated channel to one key per frame. Permute
// keys directly, including scales, without sampling through a float clock.
fn playback(seq: &mut IrAnimSequence, start: usize, fps: f32, speed: f32) {
    seq.rate = fps * speed.abs();
    fn reorder<T>(keys: &mut [T], start: usize, reverse: bool) {
        if !keys.is_empty() {
            keys.rotate_left(start % keys.len());
            if reverse {
                keys.reverse();
            }
        }
    }
    for t in &mut seq.tracks {
        reorder(&mut t.rotations, start, speed < 0.);
        reorder(&mut t.translations, start, speed < 0.);
        reorder(&mut t.scales, start, speed < 0.);
        for (i, time) in t.times.iter_mut().enumerate() {
            *time = i as f32 / seq.rate;
        }
    }
}

impl Baker<'_> {
    fn directives<'a>(
        &'a self,
        action: &'a str,
        command: &'a str,
    ) -> impl DoubleEndedIterator<Item = &'a str> {
        self.gal
            .iter()
            .filter(move |a| a.name == action)
            .flat_map(|a| &a.directives)
            .filter(move |d| d.command == command)
            .map(|d| d.arguments)
    }

    fn rate(&self, action: &str) -> f32 {
        self.directives(action, "rate")
            .find_map(|r| r.parse().ok())
            .unwrap_or(1.)
    }

    // Normal landing follows the hard-landing branch. The last blend
    // and keepset are the normal values for both moving and still landings.
    fn timing(&self, action: &str, command: &str, default: f32) -> f32 {
        self.directives(action, command)
            .next_back()
            .and_then(|s| s.split_whitespace().next()?.parse::<f32>().ok())
            .filter(|s| (0.0..=10.0).contains(s))
            .unwrap_or(default)
    }

    fn script(&self, name: &str) -> Option<&ResolvedScript> {
        self.actions
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    }

    fn resolve(&self, action: &str, rate: f32) -> Option<Clip> {
        let script = self.script(action)?;
        // Ignore mask and solver children. Follow the active child that
        // actually applies bone frames, or a direct ApplyBoneFrames (Aida).
        let (child, apply, offset, multiplier) = script
            .items
            .iter()
            .filter(|i| !i.disabled)
            .find_map(|item| match item.ability.as_str() {
                "ApplyBoneFrames" => Some((script, item, 0., 1.)),
                "ExecChildScript" => {
                    let GemValue::String(name) = item.params.get("ScriptName")?.first()? else {
                        return None;
                    };
                    let child = self.script(name)?;
                    let apply = child
                        .items
                        .iter()
                        .find(|i| !i.disabled && i.ability == "ApplyBoneFrames")?;
                    Some((
                        child,
                        apply,
                        number(item, "StartFrame", 0.),
                        number(item, "RateMultiplier", 1.),
                    ))
                }
                _ => None,
            })?;
        let GemValue::ObjectRef {
            name: Some(name), ..
        } = apply.params.get("BoneFrames")?.first()?
        else {
            return None;
        };
        let mut seq = self
            .source
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))?
            .clone();
        let start = (offset + number(apply, "StartFrame", 0.)) as usize;
        let speed = multiplier * number(apply, "RateMultiplier", 1.) * rate;
        if script.fps <= 0. || !(0.001..=100_000.).contains(&(script.fps * speed.abs())) {
            return None;
        }
        playback(&mut seq, start, script.fps, speed);
        let info = Slot {
            source_clip: child.name.clone(),
            agent_action: script.name.clone(),
            start_frame: start,
            rate: seq.rate,
            reversed: speed < 0.,
            envelope: None,
            deviation: false,
            reason: None,
        };
        Some((seq, info))
    }

    fn put(&mut self, slot: &str, (mut seq, mut info): Clip) {
        seq.name = slot.into();
        info.rate = seq.rate;
        self.clips.insert(slot.into(), (seq, info));
    }

    fn copy(&mut self, slot: &str, actions: &[&str], speed: f32) {
        if let Some(clip) = actions
            .iter()
            .find_map(|action| self.resolve(action, speed))
        {
            self.put(slot, clip);
        }
    }

    fn movement(&mut self, slot: &str, action: &str, dir: &str) {
        // Aida has no directional branches. Skaarj's normal run explicitly
        // selects Run03Frwd for both strafes. GAL uses forward duck walks sideways.
        let literal = self
            .directives(action, "script")
            .find_map(|s| s.strip_prefix('"')?.strip_suffix('"'));
        let script = match action {
            "A_Run" | "A_Walk" => literal.unwrap_or_default().to_string(),
            "A_S_Run" if self.skaarj => {
                format!("A_S_Run03{}", if dir == "Back" { "Back" } else { "Frwd" })
            }
            "A_D_Walk" if matches!(dir, "Left" | "Rght") => "A_D_WalkFrwd".into(),
            _ => format!("{action}{dir}"),
        };
        if let Some((mut seq, info)) = self.resolve(&script, self.rate(action)) {
            let duration = seq.num_frames as f32 / seq.rate;
            seq.notifies = self
                .directives(action, "notify")
                .filter(|s| s.contains("PlayMovementSound"))
                .filter_map(|s| s.split_whitespace().next()?.parse::<f32>().ok())
                .zip(["PlayFootStepLeft", "PlayFootStepRight"])
                .map(|(phase, function)| IrAnimNotify {
                    time: phase * duration,
                    function: function.into(),
                })
                .collect();
            self.put(slot, (seq, info));
        }
    }

    fn build(&mut self, merc_fem: bool) -> Result<()> {
        let story = self.gal.iter().any(|a| a.name == "A_Run");
        let still = ["A_S_Turning", "A_S_StillNormal", "A_S_Still", "A_Still"]
            .into_iter()
            .find(|a| self.directives(a, "rate").next().is_some())
            .unwrap_or("A_S_Still");
        self.copy(
            "Idle_Rest",
            &[
                "IdleWaitBreathe01_LG",
                "IdleWaitBreathe01a",
                "IdleWaitBreathe01",
            ],
            1.,
        );
        self.copy("Idle_Rifle", &["AimFrwd_Fr01_LG", "IdleWaitBreathe01a"], 1.);
        self.copy(
            "Idle_Biggun",
            &["AimFrwd_Fr01_SH", "AimFrwd_Fr01_LG", "IdleWaitBreathe01a"],
            1.,
        );
        self.copy(
            "Crouch",
            &["DuckBreathe_Fr01_LG", "DuckIdle01_LG", "stoop"],
            1.,
        );
        for (suffix, dir) in [("L", "Left"), ("R", "Rght")] {
            let actions = [
                format!("A_S_Turn{dir}None_GE0"),
                format!("A_S_Turn{dir}Large"),
                format!("A_S_Turn{dir}"),
                format!("Turn{dir}"),
            ];
            for prefix in ["Turn", "Crouch_Turn"] {
                self.copy(
                    &format!("{prefix}{suffix}"),
                    &actions.each_ref().map(String::as_str),
                    self.rate(still),
                );
            }
        }
        for (suffix, dir) in [("F", "Frwd"), ("B", "Back"), ("L", "Left"), ("R", "Rght")] {
            self.movement(
                &format!("Run{suffix}"),
                if story { "A_Run" } else { "A_S_Run" },
                dir,
            );
            self.movement(
                &format!("Walk{suffix}"),
                if story { "A_Walk" } else { "A_S_Walk" },
                dir,
            );
            self.movement(&format!("Crouch{suffix}"), "A_D_Walk", dir);
            self.copy(&format!("Swim{suffix}"), &["Swim_Fr01_LG"], 1.);
            self.jump(suffix, dir);
            self.dodges(suffix, dir, merc_fem);
        }
        self.jump("", "None");
        self.copy("Swim_Tread", &["Tread_Fr01_LG", "Tread01_Fr01_LG"], 1.);
        if !self.clips.contains_key("RunF") || !self.clips.contains_key("Idle_Rifle") {
            return Err(ParseError::EmptyAsset(
                "unresolved Golem run or idle action".into(),
            ));
        }
        let spine = self
            .rig
            .bone("Bip01 Spine1")
            .filter(|&i| (0..i as i32).contains(&self.rig.parents[i]))
            .ok_or_else(|| {
                ParseError::Unsupported("expected Spine1 below the Golem spine".into())
            })?;
        self.upper_body(spine);
        self.hits(spine);
        self.copy("DeathF", &["DeathFoldF01", "DeathFoldDieF01"], 1.);
        self.copy("gesture_point", &["U_N_SignalGo", "point"], 1.);
        for (slot, action) in [
            ("DeathB", "DeathMidHitB01"),
            ("DeathL", "DeathFallL01"),
            ("DeathR", "DeathSpinF01"),
            ("idle_chat", "IdleChat01_LG"),
            ("Idle_Character01", "IdleWaitLook01_LG"),
            ("Idle_Character02", "IdleWaitLook02_LG"),
            ("Idle_Character03", "IdleWaitLook03_LG"),
            ("gesture_beckon", "U_N_SignalHurry"),
            ("gesture_halt", "U_N_SignalStop"),
            ("gesture_cheer", "Victory01_LG"),
            ("Gesture_Taunt01", "Taunt01_LG"),
            ("Gesture_Taunt02", "Taunt02_LG"),
            ("Gesture_Taunt03", "Taunt03_LG"),
        ] {
            self.copy(slot, &[action], 1.);
        }
        Ok(())
    }

    fn jump(&mut self, suffix: &str, dir: &str) {
        // The Skaarj stock set also calls unsuffixed jump slots.
        if self.skaarj {
            self.copy(
                &format!("Jump{suffix}"),
                &[&format!("Jump{dir}01_SS")],
                self.rate("Event_A_JumpMiddle"),
            );
        }
        let start = if suffix.is_empty() {
            "JumpNone01_FT".into()
        } else {
            format!("JumpStart{dir}01_SS")
        };
        self.copy(
            &format!("Jump{suffix}_Takeoff"),
            &[&start, "JumpNone01_SS", "Jump01_LG"],
            self.rate("Event_A_JumpStart"),
        );
        self.copy(
            &format!("Jump{suffix}_Mid"),
            &[
                &format!("Jump{dir}01_FT"),
                &format!("Jump{dir}01_SS"),
                "Jump01_LG",
            ],
            self.rate("Event_A_JumpMiddle"),
        );
        let land = self
            .resolve(&format!("Land{dir}01_SS"), 1.)
            .or_else(|| self.resolve("Land_Fr01_LG", 1.));
        if let (Some((pose, mut info)), Some((base, _))) =
            (land, self.clips.get(&format!("Jump{suffix}_Mid")))
        {
            info.agent_action = "Event_A_Land".into();
            let timing = Envelope {
                blend_in_s: self.timing("Event_A_Land", "blend", 0.1),
                hold_s: self.timing("Event_A_Land", "keepset", 0.1),
                blend_out_s: 0.,
            };
            info.envelope = Some(timing);
            self.put(
                &format!("Jump{suffix}_Land"),
                (held_pose(&self.rig, base, &pose, timing), info),
            );
        }
    }

    fn dodges(&mut self, suffix: &str, dir: &str, merc_fem: bool) {
        let Some((run, _)) = self.clips.get(&format!("Run{suffix}")) else {
            return;
        };
        let Some((pose, mut info)) = self.resolve(&format!("Dodge{dir}_Fr01_LG"), 1.) else {
            return;
        };
        info.agent_action = "Event_A_Dodge".into();
        let timing = Envelope {
            blend_in_s: self.timing("Event_A_Dodge", "blend", 0.4),
            hold_s: self.timing("Event_A_Dodge", "keepset", 0.4),
            blend_out_s: self.timing("A_S_Run", "blend", 0.2),
        };
        let dodge = if pose.num_frames <= 2 {
            info.envelope = Some(timing);
            held_pose(&self.rig, run, &pose, timing)
        } else {
            pose
        };
        for prefix in ["Dodge", "DoubleJump", "WallDodge"] {
            // MercFem has authored lateral flips and rolls. Its forward
            // and backward flips use the older Flip{dir}01 naming.
            let flip = if merc_fem {
                let roll = if prefix == "WallDodge" { "Roll" } else { "" };
                self.resolve(&format!("Flip{dir}{roll}_Fr01_LG"), 1.)
                    .or_else(|| self.resolve(&format!("Flip{dir}01_LG"), 1.))
                    .map(|(seq, mut info)| {
                        info.agent_action = if info.source_clip.contains("Roll") {
                            "Event_A_FlipRoll"
                        } else {
                            "Event_A_Flip"
                        }
                        .into();
                        (seq, info)
                    })
            } else {
                None
            };
            self.put(
                &format!("{prefix}{suffix}"),
                flip.unwrap_or_else(|| (dodge.clone(), info.clone())),
            );
        }
    }

    fn upper_body(&mut self, spine: usize) {
        let mut mask = vec![0.; self.rig.parents.len()];
        for (i, &p) in self.rig.parents.iter().enumerate() {
            if i == spine || (p >= 0 && p < i as i32 && mask[p as usize] > 0.) {
                mask[i] = 1.;
            }
        }
        // X_UpperBodyOnly activates the Spine1 subtree, then overrides
        // individual nodes with percentages (50% Spine1, 75% Spine2).
        if let Some(script) = self.script("X_UpperBodyOnly") {
            for node in script
                .items
                .iter()
                .filter(|i| !i.disabled && i.ability == "NodeActivate")
                .filter_map(|i| i.params.get("NodeNames"))
                .flatten()
            {
                let GemValue::String(node) = node else {
                    continue;
                };
                let Some((percent, bone)) = node.split_once('%') else {
                    continue;
                };
                let Some((_, part)) = bone.split_once(' ') else {
                    continue;
                };
                if let (Ok(pct), Some(i)) = (
                    percent.parse::<f32>(),
                    self.rig.bone(&format!("Bip01 {part}")),
                ) {
                    mask[i] = pct / 100.;
                }
            }
        }
        // Human U_N_Default has a separate Fire branch. Skaarj has no
        // such branch, so use the bake table's fire lead-in there.
        let blend = if self.skaarj {
            0.07538
        } else {
            self.directives("U_N_Default", "blend")
                .next()
                .and_then(|s| s.parse::<f32>().ok())
                .filter(|s| (0.0..=1.0).contains(s))
                .unwrap_or(0.07538)
        };
        for (stance, weapon, idle) in [
            ("Rifle", "LG", "Idle_Rifle"),
            ("Biggun", "SH", "Idle_Biggun"),
            ("Crouch", "LG", "Crouch"),
        ] {
            for (slot, state) in [("Aimed", "Fire"), ("Burst", "FireRapid")] {
                let Some((seq, mut info)) = self
                    .resolve(&format!("U_N_{weapon}_{state}"), 1.)
                    .or_else(|| self.resolve(&format!("U_N_LG_{state}"), 1.))
                else {
                    continue;
                };
                let Some((base, _)) = self.clips.get(idle) else {
                    continue;
                };
                let frames = self
                    .script(&info.agent_action)
                    .map_or(seq.num_frames, |s| s.frames as i32)
                    .min(seq.num_frames);
                let keys = upper_keys(&self.rig, base, &seq, &mask, frames, blend);
                info.envelope = Some(Envelope {
                    blend_in_s: blend,
                    hold_s: 0.,
                    blend_out_s: 0.,
                });
                self.put(
                    &format!("{stance}_{slot}"),
                    (clip_from_keys(&seq, &keys, mask.len()), info),
                );
            }
        }
        let mut keys = Vec::new();
        let mut switch: Option<Clip> = None;
        for action in ["U_N_LG_Deactivate", "U_N_LG_Activate"] {
            if let Some((seq, info)) = self.resolve(action, 1.) {
                keys.extend(upper_keys(
                    &self.rig,
                    &self.clips["Idle_Rifle"].0,
                    &seq,
                    &mask,
                    seq.num_frames,
                    0.,
                ));
                if let Some((_, previous)) = &mut switch {
                    previous
                        .agent_action
                        .push_str(&format!(" + {}", info.agent_action));
                    if previous.source_clip != info.source_clip {
                        previous
                            .source_clip
                            .push_str(&format!(" + {}", info.source_clip));
                    }
                } else {
                    switch = Some((seq, info));
                }
            }
        }
        if let Some((seq, info)) = switch {
            self.put(
                "Weapon_Switch",
                (clip_from_keys(&seq, &keys, mask.len()), info),
            );
        }
    }

    fn hits(&mut self, spine: usize) {
        let base = self.rig.locals_at(&self.clips["Idle_Rifle"].0, 0.);
        let global = fk(&self.rig.parents, &base);
        let parent = self
            .rig
            .bone_rot_pawn(&global, self.rig.parents[spine] as usize);
        let orientation = self.rig.bone_rot_pawn(&global, spine);
        for (slot, axis) in [
            ("HitF", [0., -1., 0.]),
            ("HitB", [0., 1., 0.]),
            ("HitL", [-1., 0., 0.]),
            ("HitR", [1., 0., 0.]),
            ("Hit_Head", [0., 1., 0.]),
        ] {
            let mut keys = vec![base.clone(); 10];
            for (i, frame) in keys.iter_mut().enumerate() {
                let weight = if i < 3 {
                    i as f32 / 3.
                } else {
                    (9 - i) as f32 / 6.
                };
                let (s, c) = (4_f32.to_radians() * weight).sin_cos();
                let delta = [axis[0] * s, axis[1] * s, axis[2] * s, c];
                frame[spine].0 = qmul(qconj(parent), qmul(delta, orientation));
            }
            let seq = clip_from_keys(&IrAnimSequence::new(slot), &keys, base.len());
            let mut info = self.clips["Idle_Rifle"].1.clone();
            info.agent_action = "U2_HitRagdoll".into();
            info.deviation = true;
            info.reason = Some("Synthesized Spine1 flinch in place of runtime ragdoll");
            self.put(slot, (seq, info));
        }
    }
}

type Pose = Vec<(Q, V3)>;

fn mix(a: (Q, V3), b: (Q, V3), w: f32) -> (Q, V3) {
    if w == 0. {
        return a;
    }
    if w == 1. {
        return b;
    }
    (qslerp(a.0, b.0, w), add(a.1, scale(sub(b.1, a.1), w)))
}

fn upper_keys(
    rig: &Rig<'_>,
    idle: &IrAnimSequence,
    seq: &IrAnimSequence,
    mask: &[f32],
    frames: i32,
    lead: f32,
) -> Vec<Pose> {
    let base = rig.locals_at(idle, 0.);
    let intro = (lead * seq.rate).ceil() as i32;
    (-intro..frames)
        .map(|f| {
            let pose = rig.locals_at(seq, f.max(0) as f32);
            let weight = if f < 0 {
                (f + intro) as f32 / (seq.rate * lead)
            } else {
                1.
            };
            (0..base.len())
                .map(|i| mix(base[i], pose[i], mask[i] * weight))
                .collect()
        })
        .collect()
}

fn held_pose(
    rig: &Rig<'_>,
    base: &IrAnimSequence,
    pose: &IrAnimSequence,
    timing: Envelope,
) -> IrAnimSequence {
    let from = rig.locals_at(base, 0.);
    let to = rig.locals_at(pose, 0.);
    let frames = |seconds: f32| (seconds * 30.).round() as usize;
    let enter = frames(timing.blend_in_s);
    let hold = frames(timing.hold_s);
    let exit = frames(timing.blend_out_s);
    let n = enter + hold + exit;
    let keys: Vec<Pose> = (0..n)
        .map(|f| {
            let w = if f < enter {
                f as f32 / enter as f32
            } else if f < enter + hold {
                1.
            } else {
                (n - 1 - f) as f32 / exit as f32
            };
            from.iter().zip(&to).map(|(&a, &b)| mix(a, b, w)).collect()
        })
        .collect();
    clip_from_keys(&IrAnimSequence::new(""), &keys, from.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{IrBone, IrBoneTrack, IrInfluence, IrSkeletalMesh, IrVertex};
    use crate::ut2004_port::pose::{len, rotator_quat};

    fn sample() -> IrAnimSequence {
        let mut seq = IrAnimSequence::new("test");
        seq.num_frames = 4;
        let mut t = IrBoneTrack::new(0);
        for i in 0..4 {
            t.times.push(i as f32 / seq.rate);
            t.rotations.push(rotator_quat([0, i * 1024, 0]));
            t.translations.push([i as f32, 0., 0.]);
        }
        seq.tracks.push(t);
        seq
    }

    #[test]
    fn rotates_all_keys_at_the_agent_start() {
        let mut seq = sample();
        let before = seq.clone();
        playback(&mut seq, 3, 30., 1.);
        for (i, src) in [3, 0, 1, 2].into_iter().enumerate() {
            assert_eq!(seq.tracks[0].translations[i][0], src as f32);
            assert_eq!(seq.tracks[0].rotations[i], before.tracks[0].rotations[src]);
        }
    }

    #[test]
    fn rate_uses_the_action_clock_and_retimes_key_seconds() {
        let mut seq = sample();
        playback(&mut seq, 0, 21., 0.89);
        assert!((seq.rate - 18.69).abs() < 1e-5);
        assert!((seq.tracks[0].times[3] - 3. / 18.69).abs() < 1e-6);
    }

    #[test]
    fn negative_multiplier_reverses_keys_with_positive_time() {
        let mut seq = sample();
        playback(&mut seq, 0, 30., -0.5);
        assert_eq!(seq.rate, 15.);
        for (i, t) in seq.tracks[0].times.iter().enumerate() {
            assert_eq!(*t, i as f32 / 15.);
            assert_eq!(seq.tracks[0].translations[i][0], (3 - i) as f32);
        }
    }

    #[test]
    fn linear_dodge_and_land_envelopes() {
        let mut mesh = IrSkeletalMesh::new("pose");
        mesh.skeleton.add_bone(IrBone::new("root", -1));
        let rig = Rig::new(&mesh);
        let base = sample();
        let mut pose = base.clone();
        pose.tracks[0].translations[0][0] = 12.;
        pose.tracks[0].rotations[0] = rotator_quat([0, 16384, 0]);
        let dodge = held_pose(
            &rig,
            &base,
            &pose,
            Envelope {
                blend_in_s: 0.4,
                hold_s: 0.4,
                blend_out_s: 0.2,
            },
        );
        assert_eq!(dodge.num_frames, 30);
        let t = &dodge.tracks[0];
        for (i, x) in [(0, 0.), (6, 6.), (12, 12.), (23, 12.), (26, 6.), (29, 0.)] {
            assert!((t.translations[i][0] - x).abs() < 1e-5);
        }
        assert!((t.rotations[6][2] - 22.5_f32.to_radians().sin()).abs() < 1e-6);
        let land = held_pose(
            &rig,
            &base,
            &pose,
            Envelope {
                blend_in_s: 0.1,
                hold_s: 0.1,
                blend_out_s: 0.,
            },
        );
        assert_eq!(land.num_frames, 6);
        assert_eq!(land.tracks[0].translations[3..], [[12., 0., 0.]; 3]);
    }

    #[test]
    fn reparent_preserves_bind_animated_descendants_and_weights() {
        let mut ch = IrCharacter::new("test");
        for (name, parent, t) in [
            ("Bip01", -1, [1., 2., 3.]),
            ("Bip01 Pelvis", 0, [0., 0., 42.]),
            ("Bip01 Spine", 1, [1., 0., 8.]),
            ("Bip01 L Thigh", 2, [0., -5., -7.]),
            ("Bip01 L Calf", 3, [0., 0., -22.]),
            ("Bip01 R Thigh", 2, [0., 5., -7.]),
        ] {
            let mut b = IrBone::new(name, parent);
            b.bind_translation = t;
            b.bind_rotation = rotator_quat([1024, 512, -1024]);
            ch.skeleton.add_bone(b);
        }
        ch.sync_mesh_skeleton();
        let mut v = IrVertex::new([2., -3., 7.], [0.; 2]);
        v.influences = vec![
            IrInfluence {
                bone: 3,
                weight: 0.7,
            },
            IrInfluence {
                bone: 4,
                weight: 0.3,
            },
        ];
        ch.mesh.vertices.push(v);
        let mut seq = sample();
        for bone in [1, 2, 3] {
            let mut track = seq.tracks[0].clone();
            track.bone = bone;
            if bone != 2 {
                track.translations.clear();
            }
            seq.tracks.push(track);
        }
        ch.animations.push(seq);
        let original = ch.clone();
        reparent::reparent(&mut ch.skeleton, &mut ch.animations).unwrap();
        ch.sync_mesh_skeleton();
        assert_eq!(ch.mesh.vertices, original.mesh.vertices);
        assert_eq!(ch.skeleton.bones[3].parent, 1);
        assert_eq!(ch.skeleton.bones[5].parent, 1);
        let a = Rig::new(&original.mesh);
        let b = Rig::new(&ch.mesh);
        for f in -1..4 {
            let before = a.globals_at((f >= 0).then_some(&original.animations[0]), f as f32);
            let after = b.globals_at((f >= 0).then_some(&ch.animations[0]), f as f32);
            for (x, y) in before.iter().zip(&after) {
                assert!(len(sub(x.t, y.t)) < 1e-4);
                let delta = qmul(qconj(x.q), y.q);
                let angle = 2. * len([delta[0], delta[1], delta[2]]).atan2(delta[3].abs());
                assert!(angle.to_degrees() < 0.01);
            }
            assert!(len(sub(a.skin_mesh(&before, 1)[0], b.skin_mesh(&after, 1)[0])) < 1e-4);
        }
    }
}
