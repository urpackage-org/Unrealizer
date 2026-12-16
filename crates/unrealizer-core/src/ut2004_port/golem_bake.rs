// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Bake fixed xPawn states from the healthy, standing branches of Golem GAL.
//! The child supplies the clock and the agent applies its rate and offset. The
//! ApplyBoneFrames reference links the child to its (often differently named) IR clip.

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
    #[serde(skip)]
    unresolved: BTreeMap<String, String>,
}

#[derive(Serialize, Clone)]
struct Slot {
    source_clip: String,
    agent_action: String,
    start_frame: usize,
    start_frame_exact: f32,
    rate: f32,
    reversed: bool,
    envelope: Option<Envelope>,
    deviation: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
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
                    start_frame_exact: 0.,
                    rate: src.rate,
                    reversed: false,
                    envelope: None,
                    deviation: true,
                    reason: Some(
                        self.unresolved
                            .remove(&src.name.to_ascii_lowercase())
                            .map_or_else(
                                || "No corresponding Unreal II action".into(),
                                |a| format!("unresolved {a}"),
                            ),
                    ),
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
        unresolved: BTreeMap::new(),
    };
    baker.build(agent.eq_ignore_ascii_case("MercFemAnimsAgent.gem"))?;
    let unresolved = baker.unresolved;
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
            unresolved,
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
    unresolved: BTreeMap<String, String>,
}

fn number(item: &ResolvedItem, name: &str, default: f32) -> f32 {
    match item.params.get(name).and_then(|v| v.first()) {
        Some(GemValue::Float(x)) => *x,
        _ => default,
    }
}

// The reader expands every populated channel to one key per frame. Permute
// keys directly, including scales, without sampling through a float clock.
fn playback(
    seq: &mut IrAnimSequence,
    start: usize,
    rate: f32,
    frames: f32,
    looping: bool,
) -> Option<()> {
    let mut n = usize::try_from(seq.num_frames).ok()?;
    if n == 0 || !(0.001..=100_000.).contains(&rate.abs()) {
        return None;
    }
    // Some cyclic clips store frame zero again at the end. The agent
    // declares the period without that key. Remove it before changing phase.
    if looping && n > 1 && frames == (n - 1) as f32 {
        tracing::debug!(clip = %seq.name, n, frames, "dropping Golem loop endpoint");
        n -= 1;
    }
    let start = if looping { start % n } else { start };
    if start >= n {
        return None;
    }
    let reverse = rate < 0.;
    let count = if looping {
        n
    } else if reverse {
        start + 1
    } else {
        n - start
    };
    fn reorder<T>(keys: &mut Vec<T>, n: usize, start: usize, count: usize, reverse: bool) {
        keys.truncate(n);
        if !keys.is_empty() {
            let phase = start % keys.len();
            keys.rotate_left(phase);
            // Anchor the first key at @start in either direction.
            if reverse {
                keys[1..].reverse();
            }
            keys.truncate(count);
        }
    }
    for t in &mut seq.tracks {
        reorder(&mut t.rotations, n, start, count, reverse);
        reorder(&mut t.translations, n, start, count, reverse);
        reorder(&mut t.scales, n, start, count, reverse);
        t.times.truncate(count);
        for (i, time) in t.times.iter_mut().enumerate() {
            *time = i as f32 / rate.abs();
        }
    }
    seq.notifies.retain_mut(|notify| {
        let mut frame = notify.time * seq.rate - start as f32;
        if reverse {
            frame = -frame;
        }
        if looping {
            frame = frame.rem_euclid(n as f32);
        }
        notify.time = frame / rate.abs();
        (0.0..count as f32).contains(&frame)
    });
    seq.notifies.sort_by(|a, b| a.time.total_cmp(&b.time));
    seq.num_frames = count as i32;
    seq.rate = rate.abs();
    Some(())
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

    fn resolve(&self, action: &str, rate: f32, looping: bool) -> Option<Clip> {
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
        let exact = offset + number(apply, "StartFrame", 0.);
        if !exact.is_finite() || exact < 0. || child.fps <= 0. {
            return None;
        }
        let start = exact.round() as usize;
        let speed = multiplier * number(apply, "RateMultiplier", 1.) * rate;
        playback(&mut seq, start, child.fps * speed, script.frames, looping)?;
        let info = Slot {
            source_clip: child.name.clone(),
            agent_action: script.name.clone(),
            start_frame: start,
            start_frame_exact: exact,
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
        self.unresolved.remove(&slot.to_ascii_lowercase());
        self.clips.insert(slot.into(), (seq, info));
    }

    fn select(&mut self, slot: &str, actions: &[&str], speed: f32) -> Option<Clip> {
        static LOOPS: std::sync::LazyLock<std::collections::HashSet<String>> =
            std::sync::LazyLock::new(super::calibrate::default_loop_sequences);
        let key = slot.to_ascii_lowercase();
        // Keep the attempted action until put succeeds. A resolved child
        // can still lack the base pose needed to build a layered slot.
        for &action in actions {
            if self.script(action).is_some()
                || self.gal.iter().any(|g| g.name.eq_ignore_ascii_case(action))
            {
                self.unresolved
                    .entry(key.clone())
                    .or_insert_with(|| action.into());
                if let Some(clip) = self.resolve(action, speed, LOOPS.contains(&key)) {
                    return Some(clip);
                }
            }
        }
        None
    }

    fn copy(&mut self, slot: &str, actions: &[&str], speed: f32) {
        if let Some(clip) = self.select(slot, actions, speed) {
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
        if let Some((mut seq, mut info)) = self.select(slot, &[&script], self.rate(action)) {
            if self.skaarj && action == "A_D_Walk" && matches!(dir, "Left" | "Rght") {
                info.reason =
                    Some("Skaarj A_D_Walk explicitly uses A_D_WalkFrwd for both strafes".into());
            }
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
            self.jump(suffix, dir)?;
            self.dodges(suffix, dir, merc_fem)?;
        }
        self.jump("", "None")?;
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

    fn jump(&mut self, suffix: &str, dir: &str) -> Result<()> {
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
        // Directional land scripts carry their own offsets (4 or 5 on
        // Armor and Skaarj). Only the stationary Land_Fr01_LG starts at 0.
        let slot = format!("Jump{suffix}_Land");
        let land = self.select(&slot, &[&format!("Land{dir}01_SS"), "Land_Fr01_LG"], 1.);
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
            self.put(&slot, (held_pose(&self.rig, base, &pose, timing)?, info));
        }
        Ok(())
    }

    fn dodges(&mut self, suffix: &str, dir: &str, merc_fem: bool) -> Result<()> {
        let action = format!("Dodge{dir}_Fr01_LG");
        let pose = self.select(&format!("Dodge{suffix}"), &[&action], 1.);
        let (Some((pose, mut info)), Some((run, _))) =
            (pose, self.clips.get(&format!("Run{suffix}")))
        else {
            if self.script(&action).is_some() {
                for prefix in ["DoubleJump", "WallDodge"] {
                    self.unresolved.insert(
                        format!("{prefix}{suffix}").to_ascii_lowercase(),
                        action.clone(),
                    );
                }
            }
            return Ok(());
        };
        info.agent_action = "Event_A_Dodge".into();
        let timing = Envelope {
            blend_in_s: self.timing("Event_A_Dodge", "blend", 0.4),
            hold_s: self.timing("Event_A_Dodge", "keepset", 0.4),
            blend_out_s: self.timing("A_S_Run", "blend", 0.2),
        };
        let dodge = if pose.num_frames <= 2 {
            info.envelope = Some(timing);
            held_pose(&self.rig, run, &pose, timing)?
        } else {
            pose
        };
        for prefix in ["Dodge", "DoubleJump", "WallDodge"] {
            // MercFem has authored lateral flips and rolls. Its forward
            // and backward flips use the older Flip{dir}01 naming.
            let flip = if merc_fem {
                let roll = if prefix == "WallDodge" { "Roll" } else { "" };
                self.resolve(&format!("Flip{dir}{roll}_Fr01_LG"), 1., false)
                    .or_else(|| self.resolve(&format!("Flip{dir}01_LG"), 1., false))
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
        Ok(())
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
                if let Some((pct, part)) = mask_weight(node) {
                    if let Some(i) = self.rig.bone(&format!("Bip01 {part}")) {
                        mask[i] = pct / 100.;
                    }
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
                let name = format!("{stance}_{slot}");
                let Some((seq, mut info)) = self.select(
                    &name,
                    &[&format!("U_N_{weapon}_{state}"), &format!("U_N_LG_{state}")],
                    1.,
                ) else {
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
                self.put(&name, (clip_from_keys(&seq, &keys, mask.len()), info));
            }
        }
        let parts: Vec<_> = ["U_N_LG_Deactivate", "U_N_LG_Activate"]
            .into_iter()
            .filter_map(|action| self.select("Weapon_Switch", &[action], 1.))
            .collect();
        if let Some(clip) = weapon_switch(&self.rig, &self.clips["Idle_Rifle"].0, &mask, &parts) {
            self.put("Weapon_Switch", clip);
        }
    }

    fn hits(&mut self, spine: usize) {
        let base = self.rig.locals_at(&self.clips["Idle_Rifle"].0, 0.);
        let global = fk(&self.rig.parents, &base);
        let head = self
            .rig
            .bone_any(&["Bip01 Head", "Bip01 Neck", "Bip01 Spine2"])
            .filter(|&i| (0..i as i32).contains(&self.rig.parents[i]))
            .unwrap_or(spine);
        // In pawn space -Y tips an upright (+Z) spine backward (-X).
        for (slot, bone, axis) in [
            ("HitF", spine, [0., 1., 0.]),
            ("HitB", spine, [0., -1., 0.]),
            ("HitL", spine, [-1., 0., 0.]),
            ("HitR", spine, [1., 0., 0.]),
            ("Hit_Head", head, [0.6, -0.8, 0.]),
        ] {
            let parent = self
                .rig
                .bone_rot_pawn(&global, self.rig.parents[bone] as usize);
            let orientation = self.rig.bone_rot_pawn(&global, bone);
            let mut keys = vec![base.clone(); 10];
            for (i, frame) in keys.iter_mut().enumerate() {
                let weight = if i < 3 {
                    i as f32 / 3.
                } else {
                    (9 - i) as f32 / 6.
                };
                let (s, c) = (4_f32.to_radians() * weight).sin_cos();
                let delta = [axis[0] * s, axis[1] * s, axis[2] * s, c];
                frame[bone].0 = qmul(qconj(parent), qmul(delta, orientation));
            }
            let seq = clip_from_keys(&IrAnimSequence::new(slot), &keys, base.len());
            let mut info = self.clips["Idle_Rifle"].1.clone();
            info.agent_action = "U2_HitRagdoll".into();
            info.deviation = true;
            info.reason = Some(format!(
                "Synthesized {} flinch in place of runtime ragdoll",
                self.rig.mesh.skeleton.bones[bone].name
            ));
            self.put(slot, (seq, info));
        }
    }
}

fn mask_weight(node: &str) -> Option<(f32, &str)> {
    let (percent, bone) = node.split_once('%')?;
    let (_, part) = bone.trim().split_once(char::is_whitespace)?;
    Some((percent.trim().parse().ok()?, part.trim()))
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

fn masked_pose(base: &[(Q, V3)], pose: Pose, mask: &[f32], weight: f32) -> Pose {
    base.iter()
        .zip(pose)
        .zip(mask)
        .map(|((&a, b), &m)| mix(a, b, m * weight))
        .collect()
}

fn weapon_switch(
    rig: &Rig<'_>,
    idle: &IrAnimSequence,
    mask: &[f32],
    parts: &[Clip],
) -> Option<Clip> {
    let mut info = parts.first()?.1.clone();
    let mut template = IrAnimSequence::new("Weapon_Switch");
    let duration = |seq: &IrAnimSequence| f64::from(seq.num_frames) / f64::from(seq.rate);
    let total: f64 = parts.iter().map(|(seq, _)| duration(seq)).sum();
    let higher = parts
        .iter()
        .map(|(seq, _)| f64::from(seq.rate))
        .fold(0., f64::max);
    // Choose the smallest frame count at or above the faster clock that
    // puts the join on a key. Bound expansion by the GEM frame limit. If
    // fractional rates have no such grid, still preserve the total duration.
    const MAX_FRAMES: usize = 100_000;
    let minimum = (total * higher - 1e-6).ceil() as usize;
    if !(1..=MAX_FRAMES).contains(&minimum) {
        return None;
    }
    let split = duration(&parts[0].0) / total;
    let frames = (minimum..=MAX_FRAMES)
        .find(|&n| {
            let join = split * n as f64;
            (join - join.round()).abs() < 1e-6
        })
        .unwrap_or(minimum);
    let rate = frames as f64 / total;
    template.rate = rate as f32;
    let base = rig.locals_at(idle, 0.);
    let mut keys = Vec::with_capacity(frames);
    let mut elapsed = 0.;
    for (i, (seq, part)) in parts.iter().enumerate() {
        if i > 0 {
            info.agent_action
                .push_str(&format!(" + {}", part.agent_action));
            if info.source_clip != part.source_clip {
                info.source_clip
                    .push_str(&format!(" + {}", part.source_clip));
            }
        }
        for mut notify in seq.notifies.iter().cloned() {
            notify.time += elapsed as f32;
            template.notifies.push(notify);
        }
        let end = elapsed + duration(seq);
        while keys.len() < (end * rate).round() as usize {
            let frame = ((keys.len() as f64 / rate - elapsed) * f64::from(seq.rate)) as f32;
            keys.push(masked_pose(&base, rig.locals_at(seq, frame), mask, 1.));
        }
        elapsed = end;
    }
    Some((clip_from_keys(&template, &keys, mask.len()), info))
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
            masked_pose(&base, pose, mask, weight)
        })
        .collect()
}

fn held_pose(
    rig: &Rig<'_>,
    base: &IrAnimSequence,
    pose: &IrAnimSequence,
    timing: Envelope,
) -> Result<IrAnimSequence> {
    let template = IrAnimSequence::new("");
    let frames = |seconds: f32| (seconds * template.rate).round() as usize;
    let enter = frames(timing.blend_in_s);
    let hold = frames(timing.hold_s);
    let exit = frames(timing.blend_out_s);
    let n = enter + hold + exit;
    if n == 0 {
        return Err(ParseError::EmptyAsset(
            "Golem envelope rounds to zero frames".into(),
        ));
    }
    let from = rig.locals_at(base, 0.);
    let to = rig.locals_at(pose, 0.);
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
    Ok(clip_from_keys(&template, &keys, from.len()))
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

    fn direct(name: &str, start: f32) -> ResolvedScript {
        ResolvedScript {
            name: name.into(),
            fps: 30.,
            frames: 4.,
            params: BTreeMap::new(),
            items: vec![ResolvedItem {
                ability: "ApplyBoneFrames".into(),
                thread: 0,
                disabled: false,
                params: BTreeMap::from([
                    (
                        "BoneFrames".into(),
                        vec![GemValue::ObjectRef {
                            index: 1,
                            name: Some("test".into()),
                        }],
                    ),
                    ("StartFrame".into(), vec![GemValue::Float(start)]),
                ]),
            }],
        }
    }

    fn baker<'a>(
        mesh: &'a IrSkeletalMesh,
        source: &'a [IrAnimSequence],
        actions: Vec<ResolvedScript>,
    ) -> Baker<'a> {
        Baker {
            skaarj: false,
            rig: Rig::new(mesh),
            source,
            gal: vec![],
            actions,
            clips: BTreeMap::new(),
            unresolved: BTreeMap::new(),
        }
    }

    #[test]
    fn child_clock_and_fractional_offsets_survive_resolution() {
        let mesh = IrSkeletalMesh::new("test");
        let source = [sample()];
        let mut outer = direct("outer", 0.);
        outer.fps = 21.;
        outer.items[0].ability = "ExecChildScript".into();
        outer.items[0].params = BTreeMap::from([
            ("ScriptName".into(), vec![GemValue::String("child".into())]),
            ("StartFrame".into(), vec![GemValue::Float(1.25)]),
            ("RateMultiplier".into(), vec![GemValue::Float(0.5)]),
        ]);
        let b = baker(&mesh, &source, vec![outer, direct("child", 0.5)]);
        let (seq, info) = b.resolve("outer", 0.8, true).unwrap();
        assert_eq!(seq.rate, 12.);
        assert_eq!(seq.tracks[0].translations[0][0], 2.);
        let report = serde_json::to_value(info).unwrap();
        assert_eq!(report["start_frame"], 2);
        assert_eq!(report["start_frame_exact"], 1.75);
    }

    #[test]
    fn loop_endpoint_is_removed_before_rotation_on_every_channel() {
        let mut seq = sample();
        let t = &mut seq.tracks[0];
        t.scales = t.translations.clone();
        t.rotations.push(t.rotations[0]);
        t.translations.push(t.translations[0]);
        t.scales.push(t.scales[0]);
        t.times.push(4. / seq.rate);
        seq.num_frames = 5;
        playback(&mut seq, 3, 30., 4., true).unwrap();
        let t = &seq.tracks[0];
        assert_eq!(seq.num_frames, 4);
        assert_eq!(t.times.len(), 4);
        assert_eq!(t.rotations.len(), 4);
        assert_eq!(t.scales, t.translations);
        assert_eq!(
            t.translations.iter().map(|p| p[0]).collect::<Vec<_>>(),
            [3., 0., 1., 2.]
        );
    }

    #[test]
    fn one_shots_trim_and_landing_samples_its_own_start() {
        let mut mesh = IrSkeletalMesh::new("test");
        mesh.skeleton.add_bone(IrBone::new("root", -1));
        let source = [sample()];
        let mut b = baker(
            &mesh,
            &source,
            vec![
                direct("JumpStartFrwd01_SS", 1.),
                direct("JumpFrwd01_FT", 2.),
                direct("LandFrwd01_SS", 3.),
                direct("once", 1.),
            ],
        );
        b.jump("F", "Frwd").unwrap();
        assert_eq!(b.clips["JumpF_Takeoff"].0.num_frames, 3);
        assert_eq!(b.clips["JumpF_Mid"].0.num_frames, 2);
        let (land, info) = &b.clips["JumpF_Land"];
        assert_eq!(info.start_frame, 3);
        assert_eq!(land.tracks[0].translations[0][0], 2.);
        assert_eq!(land.tracks[0].translations.last().unwrap()[0], 3.);
        for slot in ["DeathF", "gesture_point"] {
            b.copy(slot, &["once"], 1.);
            let seq = &b.clips[slot].0;
            assert_eq!(seq.num_frames, 3);
            assert_eq!(seq.tracks[0].times, [0., 1. / 30., 2. / 30.]);
            assert_eq!(seq.tracks[0].translations.last().unwrap()[0], 3.);
        }
    }

    #[test]
    fn switch_resamples_both_parts_and_offsets_notifications_in_seconds() {
        let mut mesh = IrSkeletalMesh::new("test");
        mesh.skeleton.add_bone(IrBone::new("root", -1));
        let mut source = [sample(), sample()];
        source[1].name = "second".into();
        for (i, seq) in source.iter_mut().enumerate() {
            seq.notifies.push(IrAnimNotify {
                time: 1. / seq.rate,
                function: format!("event{i}"),
            });
        }
        let mut off = direct("U_N_LG_Deactivate", 0.);
        off.fps = 12.;
        let mut on = direct("U_N_LG_Activate", 0.);
        on.fps = 24.;
        on.items[0].params.get_mut("BoneFrames").unwrap()[0] = GemValue::ObjectRef {
            index: 2,
            name: Some("second".into()),
        };
        let mut b = baker(&mesh, &source, vec![off, on]);
        b.copy("Idle_Rifle", &["U_N_LG_Deactivate"], 1.);
        b.upper_body(0);
        let (seq, info) = &b.clips["Weapon_Switch"];
        assert_eq!((seq.rate, seq.num_frames), (24., 12));
        assert_eq!(info.rate, 24.);
        let t = &seq.tracks[0];
        assert_eq!(t.translations[1][0], 0.5);
        assert_eq!(t.translations[8][0], 0.);
        assert_eq!(t.translations[9][0], 1.);
        assert_eq!(seq.notifies.len(), 2);
        assert_eq!(seq.notifies[0].time, 1. / 12.);
        assert_eq!(seq.notifies[1].function, "event1");
        assert_eq!(seq.notifies[1].time, 4. / 12. + 1. / 24.);

        // Neither part is an integral number of keys at the other's rate.
        b.actions[0].fps = 25.;
        b.upper_body(0);
        let seq = &b.clips["Weapon_Switch"].0;
        assert_eq!((seq.num_frames, seq.rate), (49, 150.));
        assert_eq!(seq.tracks[0].times[24], 4. / 25.);
        assert_eq!(seq.tracks[0].translations[24][0], 0.);
        assert_eq!(seq.notifies[1].time, 4. / 25. + 1. / 24.);
    }

    #[test]
    fn zero_frame_envelope_is_rejected() {
        let mesh = IrSkeletalMesh::new("test");
        let timing = Envelope {
            blend_in_s: 0.001,
            hold_s: 0.,
            blend_out_s: 0.001,
        };
        assert!(held_pose(&Rig::new(&mesh), &sample(), &sample(), timing).is_err());
    }

    #[test]
    fn stock_fill_distinguishes_unresolved_from_absent_actions() {
        let mut ch = IrCharacter::new("subject");
        ch.skeleton.add_bone(IrBone::new("Bip01 Pelvis", -1));
        for i in 1..10 {
            ch.skeleton.add_bone(IrBone::new(format!("bone{i}"), 0));
        }
        ch.sync_mesh_skeleton();
        let mut stock = ch.clone();
        for name in ["DeathF", "DeathB"] {
            let mut seq = sample();
            seq.name = name.into();
            stock.animations.push(seq);
        }
        let mut b = baker(&ch.mesh, &[], vec![direct("broken", 0.)]);
        b.copy("DeathF", &["absent", "broken"], 1.);
        b.copy("DeathB", &["absent"], 1.);
        let mut report = BakeReport {
            agent: "test".into(),
            slots: BTreeMap::new(),
            reparent: reparent::Audit::default(),
            unresolved: b.unresolved,
        };
        report.fill_missing(&mut ch, &stock).unwrap();
        assert_eq!(
            report.slots["DeathF"].reason.as_deref(),
            Some("unresolved broken")
        );
        assert_eq!(
            report.slots["DeathB"].reason.as_deref(),
            Some("No corresponding Unreal II action")
        );
    }

    #[test]
    fn head_flinch_leaves_spine_alone_and_back_hit_tips_it_backward() {
        let mut mesh = IrSkeletalMesh::new("test");
        for (i, name) in ["root", "Bip01 Spine1", "Bip01 Neck", "Bip01 Head"]
            .iter()
            .enumerate()
        {
            mesh.skeleton.add_bone(IrBone::new(*name, i as i32 - 1));
        }
        let source = [sample()];
        let mut b = baker(&mesh, &source, vec![direct("idle", 0.)]);
        b.copy("Idle_Rifle", &["idle"], 1.);
        b.hits(1);
        let head = b.rig.locals_at(&b.clips["Hit_Head"].0, 3.);
        let back = b.rig.locals_at(&b.clips["HitB"].0, 3.);
        assert_eq!(head[1], b.rig.bind_local[1]);
        assert_ne!(head[3], b.rig.bind_local[3]);
        assert_ne!(head[3].0, back[1].0);
        assert_eq!(back[3], b.rig.bind_local[3]);
        assert!(crate::ut2004_port::pose::qrot(back[1].0, [0., 0., 1.])[0] < 0.);
    }

    #[test]
    fn mask_accepts_both_percent_spellings() {
        for node in ["50% Merc Spine1", "50%Merc Spine1"] {
            assert_eq!(mask_weight(node), Some((50., "Spine1")));
        }
    }

    #[test]
    fn armor_agent_upper_body_weights_if_installed() {
        let Some(home) = std::env::home_dir() else {
            return;
        };
        let Some(path) = crate::games::default_steam_roots(&home).into_iter()
            .map(|root| root.join("steamapps/common/Unreal II The Awakening/Meshes/Characters/Biped/ArmorAnimsAgent.gem"))
            .find(|p| p.is_file()) else { return };
        let raw = std::fs::read(path).unwrap();
        let actions = scripts(&raw).unwrap();
        let mask = actions
            .iter()
            .find(|s| s.name == "X_UpperBodyOnly")
            .unwrap();
        let weights: Vec<_> = mask
            .items
            .iter()
            .filter(|i| !i.disabled && i.ability == "NodeActivate")
            .filter_map(|i| i.params.get("NodeNames"))
            .flatten()
            .filter_map(|node| match node {
                GemValue::String(text) => mask_weight(text),
                _ => None,
            })
            .collect();
        assert!(weights.contains(&(50., "Spine1")));
        assert!(weights.contains(&(75., "Spine2")));
    }

    #[test]
    fn rotates_all_keys_at_the_agent_start() {
        let mut seq = sample();
        let before = seq.clone();
        playback(&mut seq, 3, 30., 4., true).unwrap();
        for (i, src) in [3, 0, 1, 2].into_iter().enumerate() {
            assert_eq!(seq.tracks[0].translations[i][0], src as f32);
            assert_eq!(seq.tracks[0].rotations[i], before.tracks[0].rotations[src]);
        }
    }

    #[test]
    fn playback_retimes_key_seconds() {
        let mut seq = sample();
        playback(&mut seq, 0, 30. * 0.89, 4., true).unwrap();
        assert!((seq.rate - 26.7).abs() < 1e-5);
        assert!((seq.tracks[0].times[3] - 3. / 26.7).abs() < 1e-6);
    }

    #[test]
    fn negative_multiplier_reverses_keys_with_positive_time() {
        let mut seq = sample();
        playback(&mut seq, 1, -15., 4., true).unwrap();
        assert_eq!(seq.rate, 15.);
        for (i, t) in seq.tracks[0].times.iter().enumerate() {
            assert_eq!(*t, i as f32 / 15.);
            assert_eq!(seq.tracks[0].translations[i][0], [1., 0., 3., 2.][i]);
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
        )
        .unwrap();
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
        )
        .unwrap();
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
