// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Runtime data for the selected GAL branches. The JSON records source
//! decisions. Only native triggers and live controls belong in the runtime.
use super::*;
use serde_json::{json, Value};
use std::fmt::Write;

#[derive(Serialize, Default)]
pub(super) struct Rules {
    schema_version: u32,
    #[serde(serialize_with = "json_rows")]
    actions: Vec<Action>,
    #[serde(serialize_with = "json_rows")]
    idle_pool: Vec<Idle>,
    idle_min_s: f32,
    idle_max_s: f32,
    min_is_turning_rate: f32,
    turns: Vec<Value>,
    #[serde(serialize_with = "json_rows")]
    aim: Vec<Look>,
    upper_mask: Vec<Value>,
    strafes: Vec<Value>,
    footsteps: Vec<Value>,
    fire_blend_s: f32,
    #[serde(skip)]
    hits: Vec<String>,
    #[serde(skip)]
    stock_arms: bool,
}

// Keep the v1 sidecar's sorted keys and exact f32-to-JSON number expansion.
fn json_rows<S: serde::Serializer, T: Serialize>(
    rows: &[T],
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serde_json::to_value(rows)
        .map_err(serde::ser::Error::custom)?
        .serialize(serializer)
}

#[derive(Serialize)]
struct Action {
    sequence: String,
    runtime_sequence: String,
    agent: String,
    agent_action: String,
    gal_action: String,
    #[serde(flatten)]
    timing: Envelope,
    baked_envelope: bool,
    baked_mask: bool,
    wait_blend_out: bool,
    upper_body: bool,
    sync_anim_all: bool,
    fps: f32,
    duration_s: f32,
    looping: bool,
}

#[derive(Serialize, Clone)]
struct Idle {
    stance: String,
    sequence: String,
    weight: u32,
}

#[derive(Serialize)]
struct Look {
    agent: String,
    solver: String,
    blend_in_s: f32,
    bone: String,
    target: String,
    clamp_deg: V3,
    scale: V3,
    speed: V3,
    affect_children: bool,
    relative: bool,
    local_origin: bool,
    use_default: bool,
    process_blend: bool,
    clamp_base: &'static str,
}

impl Rules {
    pub(super) fn referenced_sequences(&self) -> std::collections::HashSet<String> {
        let mut out = std::collections::HashSet::new();
        let mut add = |s: &str| {
            if !s.is_empty() {
                out.insert(s.to_ascii_lowercase());
            }
        };
        for a in &self.actions {
            add(&a.sequence);
            add(&a.runtime_sequence);
        }
        for i in &self.idle_pool {
            add(&i.sequence);
        }
        for h in &self.hits {
            add(h);
        }
        fn collect_json(v: &Value, out: &mut std::collections::HashSet<String>) {
            match v {
                Value::String(s) if !s.is_empty() => {
                    out.insert(s.to_ascii_lowercase());
                }
                Value::Array(arr) => {
                    for x in arr {
                        collect_json(x, out);
                    }
                }
                Value::Object(map) => {
                    for x in map.values() {
                        collect_json(x, out);
                    }
                }
                _ => {}
            }
        }
        for v in &self.turns {
            collect_json(v, &mut out);
        }
        for v in &self.strafes {
            collect_json(v, &mut out);
        }
        out
    }
}

impl Look {
    /// `NodeLook` keeps roll first, `NodeLook2` has no roll.
    fn yaw(&self) -> usize {
        1 + usize::from(self.solver == "NodeLook")
    }
}

fn standing(b: &Baker<'_>) -> &'static str {
    if b.gal.iter().any(|g| g.name == "A_Still") {
        "A_Still"
    } else if b.skaarj {
        "A_S_StillNormal"
    } else {
        "A_S_Still"
    }
}

fn branch<'a>(b: &'a Baker<'_>, seq: &str, s: &'a Slot) -> &'a str {
    if s.agent_action.starts_with("Event_") {
        return &s.agent_action;
    }
    if seq.starts_with("U2_") && seq.ends_with("Still") {
        return "U_Default";
    }
    if seq.contains("Turn") && b.gal.iter().any(|g| g.name == "A_S_Turning") {
        return "A_S_Turning";
    }
    if seq.contains("Turn") || seq.contains("Idle") || seq == "idle_chat" {
        return standing(b);
    }
    if seq.starts_with("Jump") {
        return if seq.ends_with("_Takeoff") {
            "Event_A_JumpStart"
        } else {
            "Event_A_JumpMiddle"
        };
    }
    if seq.starts_with("Swim") {
        return "A_W_Default";
    }
    if seq.starts_with("Death") {
        return "Event_A_Death";
    }
    if seq.starts_with("Gesture_Taunt") {
        return if standing(b) == "A_Still" {
            "U_GestureRandom"
        } else {
            "Event_U_Taunt"
        };
    }
    match seq {
        "Crouch" => "A_D_Still",
        "gesture_point" => "Event_U_SignalGo",
        "gesture_beckon" => "Event_U_SignalHurry",
        "gesture_halt" => "Event_U_SignalStop",
        "gesture_cheer" => "Event_A_Victory",
        _ if s.agent_action.starts_with("U_N_") => "U_N_Default",
        _ => &s.gal_action,
    }
}

impl Rules {
    pub fn personality(b: &Baker<'_>) -> Result<Self> {
        let mut rules = Self {
            schema_version: 1,
            // Engine.u Pawn class default, inherited by the supported bipeds.
            min_is_turning_rate: 1000.,
            ..Default::default()
        };
        rules.add_idles(b);
        rules.add_actions(b)?;
        rules.look(b, "P_HeadTrack");
        Ok(rules)
    }

    /// Replace a story character's unarmed idles with their donor's stances.
    pub fn use_armed_idles(&mut self, donor: &Baker<'_>) {
        self.actions.retain(|a| {
            !donor
                .clips
                .get(&a.sequence)
                .is_some_and(|c| c.1.agent == donor.agent)
        });
        self.idle_pool.clear();
        self.add_idles(donor);
    }

    fn add_idles(&mut self, b: &Baker<'_>) {
        let rules = self;
        let story = standing(b) == "A_Still";
        let still = if story { "A_Still" } else { "A_S_Still" };
        if let Some(args) = b.directives(still, "keepchance").next() {
            let mut delay = args
                .split_whitespace()
                .filter_map(|s| s.parse::<f32>().ok());
            rules.idle_min_s = delay.next().unwrap_or_default();
            rules.idle_max_s = delay.next().unwrap_or(rules.idle_min_s);
        }
        let pool = if b.skaarj {
            "A_S_StillIdleAmbient"
        } else {
            still
        };
        let weights: Vec<u32> = b
            .directives(pool, "chance")
            .filter_map(|s| s.parse().ok())
            .collect();
        let mut idle = |stance: &str, seq: &str, index: usize| {
            let weight = weights.get(index).copied().unwrap_or(1);
            if weight > 0 && weight <= i32::MAX as u32 && b.clips.contains_key(seq) {
                rules.idle_pool.push(Idle {
                    stance: stance.into(),
                    sequence: seq.into(),
                    weight,
                });
            }
        };
        if story {
            idle("Any", "Idle_Rest", 0);
            idle("Any", "U2_Idle2", 1);
            idle("Any", "U2_Idle3", 2);
        } else if b.skaarj {
            for i in 0..weights.len() {
                idle("Ambient", &format!("U2_Idle{}", i + 1), i);
            }
        } else {
            for stance in ["Rifle", "Biggun"] {
                idle(stance, &format!("Idle_{stance}"), 0);
                for i in 2..=3 {
                    idle(stance, &format!("U2_{stance}Idle{i}"), i - 1);
                }
            }
        }
    }

    fn add_actions(&mut self, b: &Baker<'_>) -> Result<()> {
        for (seq, (clip, s)) in &b.clips {
            if s.deviation || self.actions.iter().any(|a| a.sequence == *seq) {
                continue;
            }
            let suffix = seq
                .chars()
                .next_back()
                .ok_or_else(|| ParseError::EmptyAsset("empty Golem sequence name".into()))?;
            let action = branch(b, seq, s);
            let fire = action != "U_Default"
                && (s.agent_action.ends_with("_Fire") || s.agent_action.ends_with("_FireRapid"));
            let ambient = s.agent_action.starts_with("U_N_") && s.agent_action.contains("Ambient");
            let blend = if fire {
                self.fire_blend_s
            } else if action == "A_Still" && !seq.contains("Turn") {
                b.directives(action, "blend")
                    .next()
                    .and_then(|s| s.parse().ok())
                    .filter(|s| (0.0..=10.0).contains(s))
                    .unwrap_or(0.)
            } else {
                b.timing(action, "blendin", b.timing(action, "blend", 0.))
            };
            let env = s.envelope.unwrap_or(Envelope {
                blend_in_s: blend,
                hold_s: b.timing(action, "keepset", 0.),
                // GAL transitions normally take their time from the incoming
                // action. Zero means no independently timed exit.
                blend_out_s: b.timing(action, "blendout", 0.),
            });
            let raw = if s.agent_action == "Event_A_Dodge" && s.envelope.is_some() {
                format!("U2_Dodge{suffix}")
            } else {
                format!("U2_{seq}")
            };
            // A MercFem flip can coexist with an unused U2_Dodge pose.
            let runtime = if s.envelope.is_some() && b.clips.contains_key(&raw) {
                &raw
            } else {
                seq
            };
            let synced = if action == "U_N_Default" {
                ambient && s.agent_action.ends_with("Run")
            } else {
                b.directives(action, "syncchannel").any(|s| s == "AnimAll")
            };
            let upper = s.agent_action.starts_with("U_N_")
                && (ambient
                    || fire
                    || s.agent_action.ends_with("_DuckWalkFire")
                    || s.agent_action.ends_with("_Activate")
                    || s.agent_action.ends_with("_Deactivate"));
            self.actions.push(Action {
                sequence: seq.clone(),
                runtime_sequence: runtime.clone(),
                agent: s.agent.clone(),
                agent_action: s.agent_action.clone(),
                gal_action: action.into(),
                timing: env,
                baked_envelope: s.envelope.is_some(),
                baked_mask: s.layered,
                wait_blend_out: seq.contains("Turn")
                    && b.directives(action, "waitblendout").any(|v| v == "1"),
                upper_body: upper,
                sync_anim_all: synced,
                fps: clip.rate,
                duration_s: s.duration_s,
                looping: s.first_playback()?.looping,
            });
            for n in &clip.notifies {
                if n.function.starts_with("PlayFootStep") {
                    self.footsteps.push(json!({
                        "sequence": seq, "event_name": n.function,
                        "time_s": n.time, "phase": n.time/s.duration_s
                    }));
                }
            }
        }
        Ok(())
    }

    pub fn finish(mut self, b: &Baker<'_>) -> Result<Self> {
        self.fire_blend_s = b
            .clips
            .get("Rifle_Aimed")
            .and_then(|(_, s)| s.envelope)
            .map_or(0.07538, |e| e.blend_in_s);
        self.add_actions(b)?;
        self.look(b, "P_WeaponAim");
        // Synthesized hits have no measured GAL action.
        self.hits = b
            .clips
            .iter()
            .filter(|(_, (_, slot))| slot.agent_action == "U2_HitRagdoll")
            .map(|(name, _)| name.clone())
            .collect();
        // U2.u supplies TurnAngle separately from the bIsTurning gate.
        // Armor's four GE branches resolve to the same clip for each side.
        if b.clips.contains_key("TurnL") && b.clips.contains_key("TurnR") {
            let clear = b.directives("A_S_Turning", "set").any(|s| s == "AnimUpper");
            for degrees in [0, 45, 90, 135] {
                self.turns.push(json!({
                    "min_deg": degrees, "min_rot_units": degrees*8192/45,
                    "left_seq": "TurnL", "right_seq": "TurnR",
                    "clear_anim_upper": clear
                }));
            }
        }
        for (layer, bone, alpha, effective) in [
            (1, "Spine1", 0.5, 0.5),
            (2, "Spine2", 0.5, 0.75),
            (3, "L Clavicle", 1., 1.),
            (3, "R Clavicle", 1., 1.),
            (3, "Neck", 1., 1.),
        ] {
            let bone = format!("Bip01 {bone}");
            if b.rig.bone(&bone).is_some() {
                self.upper_mask.push(
                    json!({"layer":layer,"bone":bone,"alpha":alpha,"effective_alpha":effective}),
                );
            }
        }
        if b.skaarj {
            for seq in ["RunL", "RunR", "WalkL", "WalkR"] {
                if let Some((_, slot)) = b.clips.get(seq) {
                    let clear = b
                        .directives(&slot.gal_action, "set")
                        .any(|s| s == "AnimUpper");
                    self.strafes.push(json!({
                        "sequence": seq, "gal_action": slot.gal_action, "child": slot.source_clip,
                        "start_frame": slot.start_frame_exact, "clear_anim_upper": clear,
                        "yaw_deg": null, "has_yaw": false, "baked": false,
                        "pivot": "Bip01 Pelvis", "counter_root": "Bip01 Spine"
                    }));
                }
            }
        }
        Ok(self)
    }

    /// Every clip brings its own stock arms, so no separate arm layer holds
    /// the gun and nothing drops it for a sideways run.
    pub fn follow_stock_arms(&mut self, slots: &BTreeMap<String, Slot>) {
        self.stock_arms = true;
        self.actions.retain(|a| slots.contains_key(&a.sequence));
        self.idle_pool.retain(|i| slots.contains_key(&i.sequence));
        self.strafes.clear();
        if ["Crouch_TurnL", "Crouch_TurnR"]
            .iter()
            .all(|s| slots.get(*s).is_some_and(|s| s.deviation))
        {
            self.turns.push(json!({
                "min_deg": 0, "min_rot_units": 0, "crouched": true,
                "left_seq": "Crouch_TurnL", "right_seq": "Crouch_TurnR",
                "clear_anim_upper": self.turns.iter().any(|t| t["clear_anim_upper"] == true)
            }));
        }
        self.footsteps
            .retain(|row| !row["sequence"].as_str().is_some_and(sideways));
        // Sidesteps and crouched turns use stock clips on Unreal II's blends.
        for a in self.actions.iter_mut().filter(|a| stock_step(&a.sequence)) {
            let slot = &slots[&a.sequence];
            a.runtime_sequence = a.sequence.clone();
            a.agent = slot.agent.clone();
            a.agent_action = slot.agent_action.clone();
            (a.baked_envelope, a.baked_mask) = (false, false);
            (a.fps, a.duration_s) = (slot.rate, slot.duration_s);
        }
        for a in &mut self.actions {
            // UT2004's gun change is as quick as a shot and blends like one.
            let Some(slot) = slots.get("Weapon_Switch").filter(|s| s.deviation) else {
                break;
            };
            if a.sequence == "Weapon_Switch" {
                a.agent = slot.agent.clone();
                a.agent_action = slot.agent_action.clone();
                a.timing = Envelope {
                    blend_in_s: self.fire_blend_s,
                    hold_s: 0.,
                    blend_out_s: 0.12,
                };
                (a.baked_envelope, a.baked_mask) = (false, false);
                (a.fps, a.duration_s) = (slot.rate, slot.duration_s);
            }
        }
        for row in &mut self.turns {
            row["clear_anim_upper"] = false.into();
        }
        let ambient: Vec<_> = self
            .idle_pool
            .iter()
            .filter(|i| i.stance == "Ambient")
            .cloned()
            .collect();
        for mut idle in ambient {
            idle.stance = "Biggun".into();
            idle.sequence = idle.sequence.replace("U2_Idle", "U2_BiggunIdle");
            self.idle_pool.push(idle);
        }
        for idle in &mut self.idle_pool {
            if idle.stance == "Ambient" {
                idle.stance = "Rifle".into();
            }
        }
    }

    fn look(&mut self, b: &Baker<'_>, script: &str) {
        let Some(s) = b.script(script) else { return };
        // Only a blend directly on this solver channel belongs to it.
        let blend = b
            .gal
            .iter()
            .filter(|a| a.name == "Default")
            .flat_map(|a| a.directives.windows(2))
            .find(|pair| {
                pair[0].command == "script"
                    && pair[0].arguments.trim_matches('"') == script
                    && pair[1].command == "blend"
            })
            .and_then(|pair| pair[1].arguments.parse::<f32>().ok())
            .filter(|s| (0.0..=10.0).contains(s))
            .unwrap_or(0.);
        for i in s
            .items
            .iter()
            .filter(|i| !i.disabled && matches!(i.ability.as_str(), "NodeLook2" | "NodeLook"))
        {
            let string = |key: &str| match i.params.get(key).and_then(|v| v.first()) {
                Some(GemValue::String(s)) => s.as_str(),
                _ => "",
            };
            let flag = |key: &str| {
                matches!(
                    i.params.get(key).and_then(|v| v.first()),
                    Some(GemValue::Int(1))
                )
            };
            let vector = |key: &str| {
                let mut a = [0.; 3];
                for (dst, v) in a.iter_mut().zip(i.params.get(key).into_iter().flatten()) {
                    if let GemValue::Float(x) = v {
                        *dst = *x;
                    }
                }
                a
            };
            let src = string("LookNode");
            let bone = src
                .split_once(' ')
                .map_or_else(|| src.to_owned(), |(_, part)| format!("Bip01 {part}"));
            if b.rig.bone(&bone).is_none() {
                continue;
            }
            self.aim.push(Look {
                agent: b.agent.into(),
                solver: i.ability.clone(),
                blend_in_s: blend,
                bone,
                target: string("TargetNode").into(),
                clamp_deg: vector("RotClamp"),
                scale: vector("RotScale"),
                speed: vector("RotSpeed"),
                affect_children: flag("AffectChildren"),
                relative: flag("IsRelative"),
                local_origin: flag("LocalOrigin"),
                use_default: flag("UseDefault"),
                process_blend: flag("UseProcessBlend"),
                clamp_base: if string("ClampBaseNode").is_empty() {
                    ""
                } else {
                    "Bip01"
                },
            });
        }
    }

    /// Scale and limit of the weapon aim's yaw on each bone it turns.
    pub fn aim_share(&self) -> stance::AimShare {
        let mut share = stance::ARMOR_AIM;
        for (bone, share) in ["Spine1", "Spine2", "Neck"].iter().zip(&mut share) {
            let node = |n: &&Look| n.bone.strip_prefix("Bip01 ") == Some(*bone);
            if let Some(node) = self.aim.iter().rev().find(node) {
                let yaw = node.yaw();
                *share = [node.scale[yaw], node.clamp_deg[yaw].abs()];
            }
        }
        share
    }

    fn action(&self, slot: &str) -> Option<&Action> {
        self.actions.iter().find(|a| a.sequence == slot)
    }

    pub fn unrealscript(&self, name: &str, mesh: &str, species: &str) -> Result<String> {
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return Err(ParseError::Unsupported(format!(
                "invalid Golem mesh short name {name:?}"
            )));
        }
        if ![mesh, species].iter().all(|s| {
            s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.".contains(&c))
        }) {
            return Err(ParseError::Unsupported("invalid Golem UPL path".into()));
        }
        let mut out = format!(
            "class U2AnimRules_{name} extends U2AnimRules;\n\ndefaultproperties\n{{\n    MeshPath=\"{mesh}\"\n    SpeciesPath=\"{species}\"\n"
        );
        // GAL normally specifies the incoming transition. Use RunF for
        // releases to movement when there is no separate blendout.
        let run = self.action("RunF").map_or(0.2, |a| a.timing.blend_in_s);
        let idle = self
            .idle_pool
            .first()
            .and_then(|i| self.action(&i.sequence));
        let (min, max) = if self.idle_min_s > 0.
            && self.idle_max_s >= self.idle_min_s
            && self.idle_max_s.is_finite()
        {
            (self.idle_min_s, self.idle_max_s)
        } else {
            (2., 5.)
        };
        writeln!(
            out,
            "    IdleMin={min}\n    IdleMax={max}\n    IdleBlendIn={}\n    IdleBlendOut={run}",
            idle.map_or(0.4, |a| a.timing.blend_in_s)
        )
        .unwrap();
        writeln!(
            out,
            "    TurnRateThreshold={}\n    MoveThreshold=5\n    LandSpeed=100",
            self.min_is_turning_rate * 360. / 65536.
        )
        .unwrap();
        for (i, idle) in self.idle_pool.iter().enumerate() {
            let weapon = match idle.stance.as_str() {
                "Rifle" => "Idle_Rifle",
                "Biggun" => "Idle_Biggun",
                _ => "None",
            };
            writeln!(
                out,
                "    Idles({i})=(WeaponIdle={weapon},Clip={},Weight={})",
                idle.sequence, idle.weight
            )
            .unwrap();
        }
        // A_D_Still has no turning branch: a crouched row plays stock's steps on
        // the standing turn's blends.
        if let (Some(l), Some(r)) = (self.action("TurnL"), self.action("TurnR")) {
            for (index, turn) in self.turns.iter().enumerate() {
                let crouched = turn["crouched"] == true;
                let (left, right) = if crouched {
                    ("Crouch_TurnL", "Crouch_TurnR")
                } else {
                    (l.runtime_sequence.as_str(), r.runtime_sequence.as_str())
                };
                writeln!(out, "    Turns({index})=(MinDegrees={},LeftClip={left},RightClip={right}{},BlendIn={},Hold={},BlendOut={run}{})",
                    turn["min_deg"], if crouched { ",bCrouched=True" } else { "" }, l.timing.blend_in_s, l.timing.hold_s,
                    if turn["clear_anim_upper"] == true { ",bClearUpper=True" } else { "" }).unwrap();
            }
        }
        self.write_actions(&mut out, run);
        self.write_look(&mut out)?;
        if self.upper_mask.len() != 5 {
            return Err(ParseError::Unsupported(
                "Golem runtime needs all five upper mask roots".into(),
            ));
        }
        let bone = |i: usize| &self.upper_mask[i]["bone"];
        writeln!(
            out,
            "    Upper=(Spine1={},Spine2={},Neck={},LeftClavicle={},RightClavicle={})",
            bone(0),
            bone(1),
            bone(4),
            bone(2),
            bone(3)
        )
        .unwrap();
        writeln!(out, "    Strafe=(Pelvis=\"Bip01 Pelvis\",CounterBone=\"Bip01 Spine\",Scale=0,Limit=0,Speed=0,YawAxis=(Y=-1))").unwrap();
        out.push_str("}\n");
        Ok(out)
    }

    fn write_actions(&self, out: &mut String, run: f32) {
        let mut index = 0;
        for a in &self.actions {
            let slot = a.sequence.as_str();
            if slot.starts_with("U2_") || slot.contains("Turn") {
                continue;
            }
            let ground = slot.starts_with("Run")
                || slot.starts_with("Walk")
                || (slot.starts_with("Crouch") && !slot.contains('_'));
            let fire = slot.ends_with("_Aimed") || slot.ends_with("_Burst");
            let air = slot.ends_with("_Land")
                || slot.ends_with("_Takeoff")
                || slot.starts_with("Dodge")
                || slot.starts_with("WallDodge")
                || slot.starts_with("DoubleJump");
            if !ground && !air && !fire && slot != "Weapon_Switch" {
                continue;
            }
            let mut t = a.timing;
            if ground && t.blend_out_s == 0. {
                t.blend_out_s = run;
            }
            if fire {
                t.blend_in_s = self.fire_blend_s;
                t.blend_out_s = 0.12;
            } else if slot == "Weapon_Switch" && !self.stock_arms {
                t.blend_out_s = run;
            } else if !a.baked_envelope && t.hold_s > 0. {
                // An authored one-shot's lock includes the incoming tween.
                t.hold_s = (t.hold_s - t.blend_in_s).max(0.);
            }
            write!(
                out,
                "    Actions({index})=(Slot={slot},Clip={},BlendIn={},Hold={},BlendOut={}",
                a.runtime_sequence, t.blend_in_s, t.hold_s, t.blend_out_s
            )
            .unwrap();
            if a.baked_envelope && (slot == "Jump_Land" || a.agent_action == "Event_A_Dodge") {
                out.push_str(",bPose=True,PoseFrame=0");
            }
            if slot.ends_with("_Burst") {
                out.push_str(",bLoop=True");
            }
            if let Some(still) = self.action(&format!("U2_{slot}Still")).filter(|_| fire) {
                write!(
                    out,
                    ",StillClip={},StillBlendIn={}",
                    still.sequence, still.timing.blend_in_s
                )
                .unwrap();
            }
            if a.baked_mask && a.sequence == a.runtime_sequence {
                out.push_str(",bPreMasked=True");
            }
            if ground && a.sync_anim_all {
                out.push_str(",bSyncAnimAll=True");
            }
            if self
                .strafes
                .iter()
                .any(|s| s["sequence"] == slot && s["clear_anim_upper"] == true)
            {
                out.push_str(",bClearUpper=True");
            }
            out.push_str(")\n");
            index += 1;
        }
        for hit in &self.hits {
            writeln!(
                out,
                "    Actions({index})=(Slot={hit},Clip={hit},BlendIn=0,Hold=0,BlendOut=0)"
            )
            .unwrap();
            index += 1;
        }
        if self.stock_arms {
            out.push_str("    bStockArms=True\n");
            return;
        }
        // U2Weapon.PawnAgentEvent sends AmbientAlert for every real player.
        let mut index = 0;
        let heavy = self
            .action("U2_LG_AmbientAlert")
            .is_some_and(|a| a.agent.to_ascii_lowercase().contains("heavyarmor"));
        for (weapon, family) in [("LG", "Idle_Rifle"), ("SH", "Idle_Biggun")] {
            for (stance, state) in [
                ("Stand", "AmbientAlert"),
                ("Walk", "AmbientAlert"),
                ("Run", "AmbientAlertRun"),
                ("Crouch", "AmbientAlert"),
                ("CrouchWalk", "DuckWalk"),
            ] {
                // HeavyArmor maps every weapon type to LG and clears the layer
                // while ducked. It names U_N_LG_AmbientAlertWalk for a walk,
                // which does not exist, so the walk cycle keeps its own arms.
                let weapon = if heavy { "LG" } else { weapon };
                if heavy && !matches!(stance, "Stand" | "Run") {
                    continue;
                }
                let a = self.action(&format!("U2_{weapon}_{state}")).or_else(|| {
                    // Skaarj has one crouched hold and no shoulder set.
                    (stance == "Crouch")
                        .then(|| self.action("U2_LG_DuckAmbient"))
                        .flatten()
                });
                let Some(a) = a else { continue };
                write!(
                    out,
                    "    Holds({index})=(WeaponIdle={family},Stance={stance},Clip={},BlendIn={}",
                    a.sequence, a.timing.blend_in_s
                )
                .unwrap();
                if a.sync_anim_all {
                    out.push_str(",bSyncAnimAll=True");
                }
                out.push_str(")\n");
                index += 1;
            }
        }
    }

    fn write_look(&self, out: &mut String) -> Result<()> {
        // Aida and her donor both control the spine. Weapon aim wins there.
        // Each eye is a sibling, never a parent of the other eye.
        let mut count = 0;
        for bone in [
            "Bip01 Spine1",
            "Bip01 Spine2",
            "Bip01 Neck",
            "Bip01 Head",
            "eye_left01",
            "eye_right01",
        ] {
            let Some(node) = self.aim.iter().rev().find(|n| n.bone == bone) else {
                continue;
            };
            let yaw = node.yaw();
            let pitch = yaw - 1;
            if !node
                .scale
                .iter()
                .chain(&node.clamp_deg)
                .chain(&node.speed)
                .all(|v| v.is_finite())
            {
                return Err(ParseError::Unsupported(format!(
                    "invalid look parameters for {bone}"
                )));
            }
            let head = if bone == "Bip01 Head" {
                "True"
            } else {
                "False"
            };
            let eye = if bone.starts_with("eye_") {
                "True"
            } else {
                "False"
            };
            writeln!(out, "    Look({count})=(Bone=\"{bone}\",PitchScale={},YawScale={},PitchLimit={},YawLimit={},PitchSpeed={},YawSpeed={},PitchAxis=(X=0,Y=0,Z=1),YawAxis=(X=0,Y=-1,Z=0),bHead={head},bEye={eye},BlendIn={})",
                node.scale[pitch], node.scale[yaw], node.clamp_deg[pitch].abs(), node.clamp_deg[yaw].abs(),
                node.speed[pitch], node.speed[yaw], node.blend_in_s).unwrap();
            count += 1;
        }
        writeln!(out, "    LookCount={count}").unwrap();
        Ok(())
    }
}
