// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Runtime data for the selected GAL branches. Keep UnrealScript properties
//! and JSON on a single schema. The generated subclass contains only data.
use super::*;
use serde_json::{json, Value};
use std::fmt::Write;

#[derive(Serialize, Default)]
pub(super) struct Rules {
    schema_version: u32,
    actions: Vec<Value>,
    idle_pool: Vec<Value>,
    idle_min_s: f32,
    idle_max_s: f32,
    min_is_turning_rate: f32,
    turns: Vec<Value>,
    aim: Vec<Value>,
    upper_mask: Vec<Value>,
    strafes: Vec<Value>,
    footsteps: Vec<Value>,
    fire_blend_s: f32,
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
        "gesture_point" if standing(b) == "A_Still" => "Point",
        "gesture_point" => "Event_U_SignalGo",
        "gesture_beckon" => "Event_U_SignalHurry",
        "gesture_halt" => "Event_U_SignalStop",
        "gesture_cheer" => "Event_A_Victory",
        _ if s.agent_action.starts_with("U_N_") => "U_N_Default",
        _ => &s.gal_action,
    }
}

impl Rules {
    pub fn personality(b: &Baker<'_>) -> Self {
        let mut rules = Self {
            schema_version: 1,
            // Engine.u Pawn class default, inherited by the supported bipeds.
            min_is_turning_rate: 1000.,
            ..Default::default()
        };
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
            if b.clips.contains_key(seq) {
                rules
                    .idle_pool
                    .push(json!({"stance":stance,"sequence":seq,"weight":weight}));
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
        rules.add_actions(b);
        rules.look(b, "P_HeadTrack");
        rules
    }

    fn add_actions(&mut self, b: &Baker<'_>) {
        for (seq, (clip, s)) in &b.clips {
            if s.deviation || self.actions.iter().any(|a| a["sequence"] == *seq) {
                continue;
            }
            let action = branch(b, seq, s);
            let fire = s.agent_action.ends_with("_Fire") || s.agent_action.ends_with("_FireRapid");
            let ambient = s.agent_action.starts_with("U_N_") && s.agent_action.contains("Ambient");
            let blend = if fire {
                self.fire_blend_s
            } else if action == "A_Still" && !seq.contains("Turn") {
                b.directives(action, "blend")
                    .next()
                    .and_then(|s| s.parse().ok())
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
                format!("U2_Dodge{}", seq.chars().last().unwrap())
            } else {
                format!("U2_{seq}")
            };
            let runtime = if b.clips.contains_key(&raw) {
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
                    || s.agent_action.ends_with("_Activate")
                    || s.agent_action.ends_with("_Deactivate"));
            self.actions.push(json!({
                "sequence": seq, "runtime_sequence": runtime,
                "agent": s.agent, "agent_action": s.agent_action, "gal_action": action,
                "blend_in_s": env.blend_in_s, "hold_s": env.hold_s, "blend_out_s": env.blend_out_s,
                "baked_envelope": s.envelope.is_some(), "baked_mask": s.layered,
                "wait_blend_out": seq.contains("Turn") && b.directives(action,"waitblendout").any(|v|v=="1"),
                "upper_body": upper, "sync_anim_all": synced,
                "fps": clip.rate, "duration_s": s.duration_s, "looping": s.playback[0].looping
            }));
            for n in &clip.notifies {
                if n.function.starts_with("PlayFootStep") {
                    self.footsteps.push(json!({
                        "sequence": seq, "event_name": n.function,
                        "time_s": n.time, "phase": n.time/s.duration_s
                    }));
                }
            }
        }
    }

    pub fn finish(mut self, b: &Baker<'_>) -> Self {
        self.fire_blend_s = b
            .clips
            .get("Rifle_Aimed")
            .and_then(|(_, s)| s.envelope)
            .map_or(0.07538, |e| e.blend_in_s);
        self.add_actions(b);
        self.look(b, "P_WeaponAim");
        // U2.u supplies TurnAngle separately from the bIsTurning gate.
        // Armor's four GE branches resolve to the same clip for each side.
        if b.clips.contains_key("TurnL") && b.clips.contains_key("TurnR") {
            for degrees in [0, 45, 90, 135] {
                self.turns.push(json!({
                    "min_deg": degrees, "min_rot_units": degrees*8192/45,
                    "left_seq": "TurnL", "right_seq": "TurnR",
                    "crouch_left_seq": "Crouch_TurnL", "crouch_right_seq": "Crouch_TurnR"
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
        self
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
            self.aim.push(json!({
                "agent": b.agent, "solver": i.ability, "blend_in_s": blend,
                "bone": bone, "target": string("TargetNode"),
                "clamp_deg": vector("RotClamp"), "scale": vector("RotScale"), "speed": vector("RotSpeed"),
                "affect_children": flag("AffectChildren"), "relative": flag("IsRelative"),
                "local_origin": flag("LocalOrigin"), "use_default": flag("UseDefault"),
                "process_blend": flag("UseProcessBlend"),
                "clamp_base": if string("ClampBaseNode").is_empty(){""}else{"Bip01"}
            }));
        }
    }

    pub fn unrealscript(&self, name: &str) -> Result<String> {
        let mut out =
            format!("class U2AnimRules_{name} extends U2AnimRules;\n\ndefaultproperties\n{{\n");
        let value =
            serde_json::to_value(self).map_err(|e| ParseError::Unsupported(e.to_string()))?;
        for (field, v) in value.as_object().unwrap() {
            if let Some(rows) = v.as_array() {
                for (n, row) in rows.iter().enumerate() {
                    let fields = row
                        .as_object()
                        .unwrap()
                        .iter()
                        .filter(|(_, v)| !v.is_null())
                        .map(|(key, v)| Ok(format!("{key}={}", literal(v)?)))
                        .collect::<Result<Vec<_>>>()?;
                    writeln!(out, "    {field}({n})=({})", fields.join(",")).unwrap();
                }
            } else {
                writeln!(out, "    {field}={}", literal(v)?).unwrap();
            }
        }
        out.push_str("}\n");
        Ok(out)
    }
}

fn literal(v: &Value) -> Result<String> {
    match v {
        Value::Array(a) if a.len() == 3 => Ok(format!(
            "(X={},Y={},Z={})",
            literal(&a[0])?,
            literal(&a[1])?,
            literal(&a[2])?
        )),
        Value::Number(n) if n.is_f64() => Ok(format!("{}", n.as_f64().unwrap() as f32)),
        Value::Number(_) | Value::Bool(_) => Ok(v.to_string()),
        Value::String(s)
            if s.chars()
                .all(|c| c.is_ascii_alphanumeric() || " _.-+".contains(c)) =>
        {
            Ok(format!("\"{s}\""))
        }
        _ => Err(ParseError::Unsupported(format!(
            "invalid Golem default property {v}"
        ))),
    }
}
