// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Bake fixed xPawn states from the healthy, standing branches of Golem GAL.
//! ExecChildScript samples its child on the parent script clock. The
//! ApplyBoneFrames reference links the child to its (often differently named) IR clip.

mod arms;
mod donor;
mod parity;
mod reparent;
mod rules;
mod socket;
mod stance;
pub(super) use socket::weapon_socket;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::motion::{clip_from_keys, delta_retarget, DeltaMode};
use super::pose::{add, bounds, fk, qconj, qmul, qslerp, scale, sub, Rig, Q, V3};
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
    donor_agent: Option<String>,
    slots: BTreeMap<String, Slot>,
    parity_passed: bool,
    measured_slots: usize,
    deviation_skipped: usize,
    reparent: reparent::Audit,
    /// Geometry scale baked in so MESH SCALE matches the stock archetype.
    pub(super) mesh_rescale: f32,
    /// The arms and the gun follow the stock archetype.
    stock_held: bool,
    /// How the agent's weapon aim shares a turn down the spine.
    aim_share: stance::AimShare,
    #[serde(skip)]
    unresolved: BTreeMap<String, String>,
    #[serde(skip)]
    keep_rules: std::collections::HashSet<String>,
}

#[derive(Serialize, Clone)]
struct Slot {
    agent: String,
    /// The inputs to the source evaluator, retained independently of the generated keys.
    playback: Vec<parity::Playback>,
    #[serde(skip)]
    base: Option<String>,
    #[serde(skip)]
    layered: bool,
    #[serde(skip)]
    gal_action: String,
    duration_s: f32,
    parity: Option<parity::Measurement>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    stock_arms: Option<arms::StockArms>,
}

#[derive(Clone, Copy, Serialize)]
struct Envelope {
    blend_in_s: f32,
    hold_s: f32,
    blend_out_s: f32,
}

/// Move a uniform scale from MESH SCALE into the geometry. UT2004 multiplies
/// every weapon's RelativeLocation by MESH SCALE, so only the stock value
/// puts each gun's own offset where its author meant it.
fn rescale(ch: &mut IrCharacter, k: f32) {
    let grow = |v: &mut V3| *v = scale(*v, k);
    ch.mesh
        .vertices
        .iter_mut()
        .for_each(|v| grow(&mut v.position));
    rescale_bones(&mut ch.skeleton, &mut ch.animations, k);
    ch.sync_mesh_skeleton();
}

fn rescale_bones<'a>(
    skeleton: &mut crate::ir::IrSkeleton,
    clips: impl IntoIterator<Item = &'a mut IrAnimSequence>,
    k: f32,
) {
    for b in &mut skeleton.bones {
        b.bind_translation = scale(b.bind_translation, k);
    }
    for t in clips.into_iter().flat_map(|s| &mut s.tracks) {
        for v in &mut t.translations {
            *v = scale(*v, k);
        }
    }
}

impl BakeReport {
    /// Take the stock archetype's MESH SCALE without changing the size.
    pub(super) fn match_mesh_scale(
        &mut self,
        ch: &mut IrCharacter,
        stock: &IrCharacter,
        fit: &mut super::calibrate::ScaleFloorSolution,
    ) {
        let target = stock.mesh.legacy_placement.map_or(1., |p| p.scale[0]);
        let k = fit.scale[0] / target;
        rescale(ch, k);
        fit.scale = [target; 3];
        fit.scale_factor = target;
        fit.origin = scale(fit.origin, k);
        ch.mesh.legacy_placement = Some(fit.placement());
        self.mesh_rescale = k;
    }

    fn require_parity(&mut self) -> Result<()> {
        self.deviation_skipped = self.slots.values().filter(|s| s.deviation).count();
        self.measured_slots = self.slots.len() - self.deviation_skipped;
        self.parity_passed = false;
        if self.measured_slots == 0 {
            return Err(ParseError::EmptyAsset(format!(
                "Golem parity has no measured slots ({} deviations)",
                self.deviation_skipped
            )));
        }
        for (name, slot) in self.slots.iter().filter(|(_, s)| !s.deviation) {
            let m = slot.parity.as_ref().ok_or_else(|| {
                ParseError::EmptyAsset(format!("missing Golem parity measurement for {name}"))
            })?;
            if !m.passed {
                return Err(ParseError::Unsupported(format!(
                    "Golem parity failed for {name}: {m:?}"
                )));
            }
        }
        self.parity_passed = true;
        Ok(())
    }

    pub(super) fn fill_missing(&mut self, ch: &mut IrCharacter, stock: &IrCharacter) -> Result<()> {
        let rig = Rig::new(&ch.mesh);
        let donor = Rig::new(&stock.mesh);
        let idle = |s: &&IrAnimSequence| s.name.eq_ignore_ascii_case("Idle_Rifle");
        let crouch = |s: &&IrAnimSequence| s.name.eq_ignore_ascii_case("Crouch");
        let base = ch.animations.iter().find(idle).cloned();
        let reference = stock.animations.iter().find(idle);
        let own_crouch = ch.animations.iter().find(crouch).cloned();
        let stock_crouch = stock.animations.iter().find(crouch);
        let replaced = |name: &str| {
            let name = name.strip_prefix("U2_").unwrap_or(name);
            let has = |s: &IrAnimSequence| s.name.eq_ignore_ascii_case(name);
            stock_step(name) && stock.animations.iter().any(has)
        };
        self.slots.retain(|name, _| !replaced(name));
        ch.animations.retain(|s| !replaced(&s.name));
        for src in &stock.animations {
            if ch
                .animations
                .iter()
                .any(|s| s.name.eq_ignore_ascii_case(&src.name))
            {
                continue;
            }
            // A turn on the spot starts from our own crouch, which is lower than
            // stock's, so the body doesn't bob up for it.
            let on_spot = stock_step(&src.name) && !sideways(&src.name);
            let (from, stock_from) = if on_spot && own_crouch.is_some() && stock_crouch.is_some() {
                (own_crouch.as_ref(), stock_crouch)
            } else {
                (base.as_ref(), reference)
            };
            let mut fill =
                delta_retarget(&rig, from, &donor, stock_from, src, DeltaMode::MissingSlot)
                    .ok_or_else(|| {
                        ParseError::Unsupported(format!(
                            "cannot map missing slot {} from {}",
                            src.name, stock.name
                        ))
                    })?;
            if let (true, Some(base), Some(reference)) =
                (stock_step(&src.name), base.as_ref(), reference)
            {
                arms::step_like_stock((&rig, base), (&donor, reference), src, &mut fill.seq)?;
            }
            self.slots.insert(
                src.name.clone(),
                Slot {
                    agent: stock.name.clone(),
                    playback: vec![],
                    base: None,
                    layered: false,
                    gal_action: String::new(),
                    duration_s: fill.seq.num_frames as f32 / fill.seq.rate,
                    parity: None,
                    source_clip: format!("{}.{}", stock.name, src.name),
                    agent_action: "stock".into(),
                    start_frame: 0,
                    start_frame_exact: 0.,
                    rate: src.rate,
                    reversed: false,
                    envelope: None,
                    deviation: true,
                    reason: Some(if sideways(&src.name) {
                        "Unreal II turns the hips to where the pawn goes".into()
                    } else if stock_step(&src.name) {
                        "Unreal II doesn't step while it turns crouched".into()
                    } else {
                        self.unresolved
                            .remove(&src.name.to_ascii_lowercase())
                            .map_or_else(
                                || "No corresponding Unreal II action".into(),
                                |a| format!("unresolved {a}"),
                            )
                    }),
                    stock_arms: None,
                },
            );
            ch.animations.push(fill.seq);
        }
        Ok(())
    }

    /// Drop unreferenced source clips (cutscene/NPC/dialogue animations) that
    /// neither UT2004 nor `U2AnimRuntime` can play, keeping every baked slot,
    /// runtime rule target, `U2_*` sequence, and stock UT2004 animation name.
    /// Requires the matched stock UT2004 character so the full UT2004 animation
    /// contract is preserved.
    pub(super) fn prune_unused_animations(
        &self,
        ch: &mut IrCharacter,
        stock: &IrCharacter,
    ) -> usize {
        let mut keep: std::collections::HashSet<String> =
            self.slots.keys().map(|k| k.to_ascii_lowercase()).collect();
        keep.extend(self.keep_rules.iter().cloned());
        keep.extend(stock.animations.iter().map(|s| s.name.to_ascii_lowercase()));
        let before = ch.animations.len();
        ch.animations.retain(|s| {
            let low = s.name.to_ascii_lowercase();
            keep.contains(&low)
                || low.starts_with("u2_")
                || low.starts_with("gesture_")
                || matches!(
                    low.as_str(),
                    "vehicle_driving"
                        | "weapon_switch"
                        | "idle_rest"
                        | "idle_rifle"
                        | "idle_biggun"
                        | "idle_chat"
                        | "crouch"
                        | "asssmack"
                        | "throatcut"
                        | "pthrust"
                        | "specific_die"
                )
        });
        before - ch.animations.len()
    }
}

fn scripts(bytes: &[u8]) -> Result<Vec<ResolvedScript>> {
    let tables = read_gem_scripts(bytes)?
        .ok_or_else(|| ParseError::EmptyAsset("missing GemScripts".into()))?;
    Ok(resolve_actions(&tables))
}

struct Donor {
    name: String,
    gal: String,
    actions: Vec<ResolvedScript>,
    companion: PathBuf,
}

fn load_donor(source: &Path, requested: &Path, paths: &mut Vec<PathBuf>) -> Result<Donor> {
    let agent = if requested.is_file() {
        requested.to_owned()
    } else {
        let family = ["MercFem", "Armor", "HeavyArmor", "Skaarj"]
            .into_iter()
            .find(|name| requested.as_os_str().eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                ParseError::Unsupported(format!("unknown Golem donor {}", requested.display()))
            })?;
        let name = format!("{family}AnimsAgent.gem");
        let dir = source.parent().unwrap_or(Path::new("."));
        let local = dir.join(&name);
        if local.is_file() {
            local
        } else {
            dir.join("../Biped").join(name)
        }
    };
    let name = agent
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let stem = name
        .strip_suffix("Agent.gem")
        .ok_or_else(|| ParseError::Unsupported("expected *AnimsAgent.gem donor".into()))?;
    let companion = agent.with_file_name(format!("{stem}.gem"));
    let raw = std::fs::read(&agent)?;
    let gal = read_gem_agent(&raw)?.ok_or_else(|| ParseError::EmptyAsset(name.into()))?;
    let mut actions = scripts(&raw)?;
    actions.extend(scripts(&std::fs::read(&companion)?)?);
    if !paths.contains(&companion) {
        paths.push(companion.clone());
    }
    Ok(Donor {
        name: name.to_owned(),
        gal,
        actions,
        companion,
    })
}

/// The agent of a cutscene character: in the body file, or next to it as
/// `<Body>Agent.gem` (Unreal II spells `Neban.gem` and `NeBanAgent.gem`).
fn cutscene_agent(source: &Path, raw: &[u8]) -> Result<Option<(PathBuf, String)>> {
    if let Some(gal) = read_gem_agent(raw)? {
        return Ok(Some((source.to_owned(), gal)));
    }
    let Some(stem) = source.file_stem().and_then(|s| s.to_str()) else {
        return Ok(None);
    };
    let want = format!("{stem}Agent.gem");
    let dir = match source.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(&want))
        {
            return Ok(read_gem_agent(&std::fs::read(&path)?)?.map(|gal| (path, gal)));
        }
    }
    Ok(None)
}

/// The clip an agent stands still in when nothing is going on.
fn standing_script(gal: &str) -> Option<String> {
    gal_actions(gal)
        .iter()
        .find(|a| matches!(a.name, "A_Still" | "A_S_Still"))?
        .directives
        .iter()
        .filter(|d| d.command == "script")
        .find_map(|d| Some(d.arguments.strip_prefix('"')?.strip_suffix('"')?.into()))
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
    // Isaak, Hawkins and Atlantis Dalton only act in cutscenes:
    // no armed stance, no combat, and none of the named idles and gestures
    // Aida has. Their donor's agent drives them, and they keep their own
    // resting pose.
    let own = cutscene_agent(source, &raw)?;
    let led = opts.golem_donor_agent.is_some()
        && own.as_ref().is_some_and(|(_, gal)| {
            let gal = gal_actions(gal);
            !["A_Still", "U_GestureRandom"]
                .iter()
                .all(|n| gal.iter().any(|a| a.name == *n))
        });
    let embedded = own.as_ref().is_some_and(|(path, _)| path == source);
    let mut rest = None;
    let (mut agent, mut gal, mut actions) = if let (true, Some((path, gal))) =
        (led || embedded, own)
    {
        let mut actions = scripts(&raw).unwrap_or_default();
        if path != source {
            actions.extend(scripts(&std::fs::read(&path)?)?);
        }
        (path, gal, actions)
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
    let mut own_files = vec![source.to_owned()];
    own_files.extend(paths.iter().cloned());
    let mut donor = opts
        .golem_donor_agent
        .as_deref()
        .map(|p| load_donor(source, p, &mut paths))
        .transpose()?;
    let mut bundle = super::adapters::load_golem_source(source, asset, &paths, false)?;
    let ch = &mut bundle.closure.character;
    if let Some(d) = &donor {
        if !donor::rebase(
            ch,
            &d.companion,
            &donor::own_clips(&own_files, &d.companion)?,
        )? {
            bundle.notes.push(format!(
                "{}'s own skeleton was not found: borrowed poses may look off",
                d.name
            ));
        }
    }
    if led {
        if let Some(d) = donor.take() {
            bundle.notes.push(format!(
                "{} drives this character; only the resting pose is their own",
                d.name
            ));
            let own = (
                std::mem::replace(&mut agent, d.name.into()),
                std::mem::replace(&mut gal, d.gal),
                std::mem::replace(&mut actions, d.actions),
            );
            rest = standing_script(&own.1).map(|script| (script, own));
        }
    }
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
    let rest_agent = rest
        .as_ref()
        .and_then(|(_, (path, ..))| path.file_name())
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let rest = rest.and_then(|(script, (_, gal, actions))| {
        Baker {
            agent: &rest_agent,
            skaarj: false,
            rig: Rig::new(&ch.mesh),
            source: &ch.animations,
            gal: gal_actions(&gal),
            actions,
            clips: BTreeMap::new(),
            unresolved: BTreeMap::new(),
        }
        .select("Idle_Rest", &[&script], 1.)
    });
    let mut baker = Baker {
        agent: &agent,
        skaarj: agent.eq_ignore_ascii_case("SkaarjAnimsAgent.gem"),
        rig: Rig::new(&ch.mesh),
        source: &ch.animations,
        gal: gal_actions(&gal),
        actions,
        clips: BTreeMap::new(),
        unresolved: BTreeMap::new(),
    };
    baker.personality();
    if let Some(clip) = rest {
        baker.put("Idle_Rest", clip);
    }
    let mut rules = rules::Rules::personality(&baker)?;
    let story = baker.gal.iter().any(|a| a.name == "A_Still");
    // Keep script lookup scoped to one agent. Aida and MercFem both define
    // X_UpperBodyOnly, P_HeadTrack and several similarly named direct clips.
    let donor_name = donor.as_ref().map(|d| d.name.clone());
    if let Some(Donor {
        ref name,
        ref gal,
        actions,
        ..
    }) = donor
    {
        baker.agent = name;
        baker.gal = gal_actions(gal);
        baker.actions = actions;
        baker.skaarj = name.eq_ignore_ascii_case("SkaarjAnimsAgent.gem");
        // A story character has no armed stance of their own.
        if story && baker.has_script("AimFrwd_Fr01_LG") {
            baker.armed_idles();
            if baker.skaarj {
                baker.ambient_idles();
            }
            if let Some(script) = baker.unresolved.get("idle_rifle") {
                return Err(ParseError::Unsupported(format!(
                    "{name}: armed idle {script} did not resolve"
                )));
            }
            rules.use_armed_idles(&baker);
        }
    }
    baker.build(baker.agent.eq_ignore_ascii_case("MercFemAnimsAgent.gem"))?;
    let mut rules = rules.finish(&baker)?;
    let mut reference = parity::Reference::capture(&baker)?;
    if let Some((story, lift)) = baker.story_floor() {
        for (seq, info) in baker.clips.values_mut().filter(|c| c.1.agent == story) {
            lift_root(&baker.rig, seq, lift);
            reference.lift(&baker.rig, info, lift);
        }
        bundle.notes.push(format!(
            "moved the clips from {story} {lift:+.1} UU onto the combat floor"
        ));
    }
    let unresolved = baker.unresolved;
    let mut slots = BTreeMap::new();
    for (name, (seq, info)) in baker.clips {
        slots.insert(name, info);
        ch.animations.push(seq);
    }
    let reparent = reparent::reparent(&mut ch.skeleton, &mut ch.animations)?;
    ch.sync_mesh_skeleton();
    bundle.notes.push(format!(
        "Baked {} slots from {agent}{} and moved thighs outside the fire channel",
        slots.len(),
        donor_name
            .as_ref()
            .map_or(String::new(), |n| format!(" + {n}"))
    ));
    let keep_rules = rules.referenced_sequences();
    let mut report = BakeReport {
        agent,
        donor_agent: donor_name,
        parity_passed: false,
        measured_slots: 0,
        deviation_skipped: 0,
        slots,
        reparent,
        mesh_rescale: 1.,
        stock_held: false,
        aim_share: rules.aim_share(),
        unresolved,
        keep_rules,
    };
    let mut output = super::port::stage(bundle, Some(&mut report), &opts)?;
    let name = &output.summary.package_name;
    let psa = PathBuf::from(format!("{name}/Models/{name}.psa"));
    reference.rescale(report.mesh_rescale);
    reference.measure(
        output
            .files
            .get(&psa)
            .ok_or_else(|| ParseError::EmptyAsset(psa.display().to_string()))?,
        &mut report.slots,
    )?;
    report.require_parity()?;
    if report.stock_held {
        rules.follow_stock_arms(&report.slots);
    }
    let json_error = |e: serde_json::Error| ParseError::Unsupported(e.to_string());
    output.files.insert(
        format!("{name}.bake_report.json").into(),
        serde_json::to_vec_pretty(&report).map_err(json_error)?,
    );
    output.files.insert(
        format!("{name}.anim_rules.json").into(),
        serde_json::to_vec_pretty(&rules).map_err(json_error)?,
    );
    if opts.golem_rules_uc {
        if name.eq_ignore_ascii_case("U2AnimRuntime") {
            return Err(ParseError::Unsupported(
                "character name conflicts with U2AnimRuntime".into(),
            ));
        }
        let upl = output
            .files
            .get(Path::new(&format!("System/{name}.upl")))
            .ok_or_else(|| ParseError::EmptyAsset("missing Golem UPL".into()))?;
        let records = super::parse_upl(&String::from_utf8_lossy(upl));
        let record = records
            .first()
            .ok_or_else(|| ParseError::EmptyAsset("missing Golem player record".into()))?;
        let mesh = record
            .mesh()
            .ok_or_else(|| ParseError::EmptyAsset("missing Golem mesh path".into()))?;
        let short = mesh.rsplit('.').next().unwrap_or(mesh);
        let class = rules.unrealscript(short, mesh, record.species().unwrap_or_default())?;
        let path = format!("U2AnimRuntime/Classes/U2AnimRules_{short}.uc");
        if output.files.keys().any(|p| {
            p.as_os_str()
                .eq_ignore_ascii_case(std::ffi::OsStr::new(&path))
        }) {
            return Err(ParseError::Unsupported(format!(
                "duplicate Golem rules class {short}"
            )));
        }
        output.files.insert(path.into(), class.into_bytes());
        // Ship the matching runtime with the CLI. Multiple ports in the same
        // tree accumulate mesh classes without coupling character packages.
        macro_rules! stage_runtime {
            ($dir:literal, $file:literal) => {
                output.files.insert(
                    concat!($dir, $file).into(),
                    include_bytes!(concat!("../../../../runtime/U2AnimRuntime/", $file)).to_vec(),
                );
            };
        }
        stage_runtime!("U2AnimRuntime/", "Classes/U2AnimRules.uc");
        stage_runtime!("U2AnimRuntime/", "Classes/U2AnimDriver.uc");
        stage_runtime!("U2AnimRuntime/", "Classes/U2AnimDirector.uc");
        stage_runtime!("U2AnimRuntime/", "Classes/U2AnimMutator.uc");
        stage_runtime!("System/", "U2AnimRuntime.int");
        stage_runtime!("System/", "U2AnimRuntime.ucl");
    }
    Ok(output)
}

type Clip = (IrAnimSequence, Slot);

struct Baker<'a> {
    agent: &'a str,
    skaarj: bool,
    rig: Rig<'a>,
    source: &'a [IrAnimSequence],
    gal: Vec<GalAction<'a>>,
    actions: Vec<ResolvedScript>,
    clips: BTreeMap<String, Clip>,
    unresolved: BTreeMap<String, String>,
}

impl Baker<'_> {
    /// A cutscene agent stands its character on another floor than the agent
    /// that fights for them. Whose clips those are, and how far to move them.
    fn story_floor(&self) -> Option<(String, f32)> {
        let (rest, own) = self.clips.get("Idle_Rest")?;
        let (rifle, donor) = self.clips.get("Idle_Rifle")?;
        let low = |seq| bounds(&self.rig.skin_pawn(&self.rig.globals_at(Some(seq), 0.), 1)).0[2];
        let lift = low(rifle) - low(rest);
        (own.agent != donor.agent && lift.abs() >= 0.5).then(|| (own.agent.clone(), lift))
    }
}

/// Steps and jumps to the side come from the stock archetype. Unreal II's pawns
/// face where they go: some agents walk forward for these, and the rest turn the
/// hips 60 degrees to the left while the gun needs the chest 45 to the right.
fn sideways(name: &str) -> bool {
    let name = name.strip_prefix("U2_").unwrap_or(name);
    let stem = name.split('_').next().unwrap_or(name);
    stem.strip_suffix(['L', 'R'])
        .is_some_and(|s| matches!(s, "Run" | "Walk" | "Crouch" | "Jump"))
}

/// Footwork the stock archetype supplies: the side steps, and turning while
/// crouched, which Unreal II plays as its still crouch.
fn stock_step(name: &str) -> bool {
    sideways(name) || matches!(name, "Crouch_TurnL" | "Crouch_TurnR")
}

/// Move a whole clip up or down. The bake's mesh and pawn space share Z.
fn lift_root(rig: &Rig<'_>, seq: &mut IrAnimSequence, lift: f32) {
    for track in &mut seq.tracks {
        if rig.parents[track.bone] < 0 {
            for t in &mut track.translations {
                t[2] += lift;
            }
        }
    }
}

fn number(item: &ResolvedItem, name: &str, default: f32) -> f32 {
    match item.params.get(name).and_then(|v| v.first()) {
        Some(GemValue::Float(x)) => *x,
        _ => default,
    }
}

fn shift<T: Copy>(
    keys: &mut [T],
    period: usize,
    wrap: bool,
    w: f32,
    blend: impl Fn(T, T, f32) -> T,
) {
    let n = period.min(keys.len());
    if n < 2 {
        return;
    }
    let first = keys[0];
    for i in 0..n - 1 {
        keys[i] = blend(keys[i], keys[i + 1], w);
    }
    if wrap {
        keys[n - 1] = blend(keys[n - 1], first, w);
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
        if seq.num_frames <= 0 || !seq.rate.is_finite() || seq.rate <= 0. {
            return None;
        }
        let apply_rate = number(apply, "RateMultiplier", 1.);
        let exact = offset * apply_rate + number(apply, "StartFrame", 0.);
        if !exact.is_finite() || exact < 0. || !(child.fps > 0. && script.fps > 0.) {
            return None;
        }
        let start = exact.floor() as usize;
        let speed = multiplier * apply_rate * rate;
        let input = parity::Playback {
            bone_frames: seq.name.clone(),
            source_fps: seq.rate,
            child_fps: child.fps,
            script_fps: script.fps,
            gal_rate: rate,
            multiplier: multiplier * apply_rate,
            start_frame: exact,
            frames: script.frames,
            looping,
            child_script: !std::ptr::eq(child, script),
        };
        // Preserve fractional phase without changing any integer-phase keys.
        let fraction = exact.fract();
        if fraction != 0. {
            let n =
                seq.num_frames - i32::from(looping && script.frames == (seq.num_frames - 1) as f32);
            let lerp = |a, b, w| add(a, scale(sub(b, a), w));
            for track in &mut seq.tracks {
                shift(&mut track.rotations, n as usize, looping, fraction, qslerp);
                shift(&mut track.translations, n as usize, looping, fraction, lerp);
                shift(&mut track.scales, n as usize, looping, fraction, lerp);
            }
            for notify in &mut seq.notifies {
                notify.time -= fraction / seq.rate;
            }
        }
        playback(&mut seq, start, script.fps * speed, script.frames, looping)?;
        // A wrapper can stop before its child (Fire uses just 20 of 32
        // keys). Retain that limit on the raw runtime layer as well.
        if !looping && input.child_script && script.frames >= 1. {
            let limit = (script.frames * (multiplier * apply_rate).abs()).ceil() as i32;
            if limit < seq.num_frames && limit > 0 {
                seq.num_frames = limit;
                for track in &mut seq.tracks {
                    track.times.truncate(limit as usize);
                    track.rotations.truncate(limit as usize);
                    track.translations.truncate(limit as usize);
                    track.scales.truncate(limit as usize);
                }
                seq.notifies.retain(|n| n.time * seq.rate < limit as f32);
            }
        }
        let info = Slot {
            agent: self.agent.into(),
            playback: vec![input],
            parity: None,
            base: None,
            layered: false,
            gal_action: script.name.clone(),
            duration_s: seq.num_frames as f32 / seq.rate,
            source_clip: child.name.clone(),
            agent_action: script.name.clone(),
            start_frame: start,
            start_frame_exact: exact,
            rate: seq.rate,
            reversed: speed < 0.,
            envelope: None,
            deviation: false,
            reason: None,
            stock_arms: None,
        };
        Some((seq, info))
    }

    fn put(&mut self, slot: &str, (mut seq, mut info): Clip) {
        seq.name = slot.into();
        info.rate = seq.rate;
        info.duration_s = seq.num_frames as f32 / seq.rate;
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
                if let Some(clip) = self.resolve(
                    action,
                    speed,
                    LOOPS.contains(&key) || (key.starts_with("u2_") && key.contains("idle")),
                ) {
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
            info.gal_action = action.into();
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

    fn personality(&mut self) {
        self.copy(
            "Idle_Rest",
            &[
                "IdleWaitBreathe01_LG",
                "IdleWaitBreathe01a",
                "IdleWaitBreathe01",
            ],
            1.,
        );
        self.armed_idles();
        // Aida's own `point` is a cutscene pose that moves her hand one unit.
        self.copy("gesture_point", &["U_N_SignalGo"], 1.);
        for (slot, action) in [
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
        if self.gal.iter().any(|g| g.name == "A_Still") {
            for i in 1..=5 {
                self.copy(
                    &format!("Gesture_Taunt{i:02}"),
                    &[&format!("Gesture{i:02}")],
                    1.,
                );
            }
            for i in 2..=3 {
                self.copy(
                    &format!("U2_Idle{i}"),
                    &[&format!("IdleWaitBreathe{i:02}a")],
                    1.,
                );
            }
        } else if self.skaarj {
            self.ambient_idles();
        }
    }
    fn ambient_idles(&mut self) {
        for (i, action) in [
            "AimFrwd_Fr01_SM",
            "AimUp_Fr01_SM",
            "AimDn_Fr01_SM",
            "IdleWaitLook01_SM",
            "IdleWaitLook02_SM",
        ]
        .into_iter()
        .enumerate()
        {
            self.copy(&format!("U2_Idle{}", i + 1), &[action], 1.);
        }
    }

    fn has_script(&self, name: &str) -> bool {
        self.script(name).is_some()
    }

    fn armed_idles(&mut self) {
        // HeavyArmor's A_S_Still names one body idle for every weapon.
        if self
            .directives("A_S_Still", "script")
            .any(|s| s == "\"A_S_Still\"")
            && self.has_script("A_S_Still")
        {
            for slot in ["Idle_Rifle", "Idle_Biggun"] {
                self.copy(slot, &["A_S_Still"], 1.);
            }
            return;
        }
        self.copy("Idle_Rifle", &["AimFrwd_Fr01_LG", "IdleWaitBreathe01a"], 1.);
        self.copy(
            "Idle_Biggun",
            &["AimFrwd_Fr01_SH", "AimFrwd_Fr01_LG", "IdleWaitBreathe01a"],
            1.,
        );
        if self.skaarj || self.gal.iter().any(|g| g.name == "A_Still") {
            return;
        }
        for i in 2..=3 {
            for (stance, ext) in [("Rifle", "LG"), ("Biggun", "SH")] {
                self.copy(
                    &format!("U2_{stance}Idle{i}"),
                    &[&format!("AimFrwd_Fr{i:02}_{ext}")],
                    1.,
                );
            }
        }
    }

    fn build(&mut self, merc_fem: bool) -> Result<()> {
        let story = self.gal.iter().any(|a| a.name == "A_Run");
        let still = ["A_S_Turning", "A_S_StillNormal", "A_S_Still", "A_Still"]
            .into_iter()
            .find(|a| self.directives(a, "rate").next().is_some())
            .unwrap_or("A_S_Still");
        let crouch = ["DuckBreathe_Fr01_LG", "DuckIdle01_LG", "stoop"];
        self.copy("Crouch", &crouch, 1.);
        // ArmorAnims steps left for both directions with a large weapon.
        let one_way = self
            .directives(still, "script")
            .any(|s| s == "\"A_S_TurnLeftLarge\"")
            && !self
                .directives(still, "script")
                .any(|s| s == "\"A_S_TurnRghtLarge\"");
        for (suffix, dir) in [("L", "Left"), ("R", "Rght")] {
            let large = if one_way { "Left" } else { dir };
            self.copy(
                &format!("Turn{suffix}"),
                &[
                    &format!("A_S_Turn{large}Large"),
                    &format!("A_S_Turn{dir}"),
                    &format!("Turn{dir}"),
                ],
                self.rate(still),
            );
            // A_D_Still ignores Turning: a crouched pawn pivots in place.
            self.copy(&format!("Crouch_Turn{suffix}"), &crouch, 1.);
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
        for (slot, action) in [
            ("DeathB", "DeathMidHitB01"),
            ("DeathL", "DeathFallL01"),
            ("DeathR", "DeathSpinF01"),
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
            let layer = info.clone();
            info.base = Some(format!("Jump{suffix}_Mid"));
            let timing = Envelope {
                blend_in_s: self.timing("Event_A_Land", "blend", 0.1),
                hold_s: self.timing("Event_A_Land", "keepset", 0.1),
                blend_out_s: 0.,
            };
            info.envelope = Some(timing);
            let baked = held_pose(&self.rig, base, &pose, timing)?;
            self.put(&format!("U2_{slot}"), (pose, layer));
            self.put(&slot, (baked, info));
        }
        Ok(())
    }

    fn dodges(&mut self, suffix: &str, dir: &str, merc_fem: bool) -> Result<()> {
        // UT2004's own steps replace Unreal II's sideways ones; hips ahead.
        let base = if matches!(suffix, "L" | "R") {
            "RunF".into()
        } else {
            format!("Run{suffix}")
        };
        let action = format!("Dodge{dir}_Fr01_LG");
        let pose = self.select(&format!("Dodge{suffix}"), &[&action], 1.);
        let (Some((pose, mut info)), Some((run, _))) = (pose, self.clips.get(&base)) else {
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
            let baked = held_pose(&self.rig, run, &pose, timing)?;
            self.put(&format!("U2_Dodge{suffix}"), (pose, info.clone()));
            info.base = Some(base);
            info.envelope = Some(timing);
            baked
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

    fn upper_mask(&self, spine: usize) -> Vec<f32> {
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
        mask
    }

    fn upper_body(&mut self, spine: usize) {
        let mask = self.upper_mask(spine);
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
        // U_N_Default syncs the start phase with AnimAll, but the rate
        // is explicit. Keep the two channels separate for directional runs.
        if !self.skaarj {
            for weapon in ["LG", "SH"] {
                for state in ["Ambient", "AmbientAlert", "AmbientLowered"] {
                    for suffix in ["", "Run"] {
                        let action = format!("U_N_{weapon}_{state}{suffix}");
                        let speed = if suffix == "Run" {
                            self.rate("U_N_Default")
                        } else {
                            1.
                        };
                        if let Some(clip) = self.resolve(&action, speed, true) {
                            self.put(&format!("U2_{weapon}_{state}{suffix}"), clip);
                        }
                    }
                }
            }
            for weapon in ["LG", "SH"] {
                if let Some(clip) = self.resolve(&format!("U_N_{weapon}_DuckWalkFire"), 1., true) {
                    self.put(&format!("U2_{weapon}_DuckWalk"), clip);
                }
            }
        } else if let Some(clip) = self.resolve("U_N_LG_DuckAmbientA", 1., true) {
            self.put("U2_LG_DuckAmbient", clip);
        }
        // HeavyArmor forces a whole-body shot while standing or ducked still.
        let still = self
            .directives("U_Default", "script")
            .any(|s| s.contains("\"Still\""));
        for (stance, weapon, idle) in [
            ("Rifle", "LG", "Idle_Rifle"),
            ("Biggun", "SH", "Idle_Biggun"),
            ("Crouch", "LG", "Crouch"),
        ] {
            for (slot, state) in [("Aimed", "Fire"), ("Burst", "FireRapid")] {
                let name = format!("{stance}_{slot}");
                if still {
                    let action = if stance == "Crouch" {
                        "A_D_LG_Fire".into()
                    } else {
                        format!("U_N_{weapon}_FireStill")
                    };
                    if let Some(clip) = self.resolve(&action, 1., slot == "Burst") {
                        self.put(&format!("U2_{name}Still"), clip);
                    }
                }
                // U2Weapon repeats Fire while the trigger is held, so an agent
                // without a rapid clip (HeavyArmor) loops its single shot.
                let Some((seq, mut info)) = self.select(
                    &name,
                    &[
                        &format!("U_N_{weapon}_{state}"),
                        &format!("U_N_LG_{state}"),
                        &format!("U_N_{weapon}_Fire"),
                        "U_N_LG_Fire",
                    ],
                    1.,
                ) else {
                    continue;
                };
                // A mutator needs the raw layer, otherwise it applies the
                // partial spine mask and fire lead a second time.
                self.put(&format!("U2_{name}"), (seq.clone(), info.clone()));
                let Some((base, _)) = self.clips.get(idle) else {
                    continue;
                };
                let frames = self
                    .script(&info.agent_action)
                    .map_or(seq.num_frames, |s| s.frames as i32)
                    .min(seq.num_frames);
                let keys = upper_keys(&self.rig, base, &seq, &mask, frames, blend);
                info.base = Some(idle.into());
                info.layered = true;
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
        for part in &parts {
            self.put(
                &format!("U2_{}", part.1.agent_action.trim_start_matches("U_N_")),
                part.clone(),
            );
        }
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
            info.playback.clear();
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
    info.base = Some("Idle_Rifle".into());
    info.layered = true;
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
            info.playback.extend_from_slice(&part.playback);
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
    use crate::ut2004_port::pose::qrot;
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
            agent: "test",
            skaarj: false,
            rig: Rig::new(mesh),
            source,
            gal: vec![],
            actions,
            clips: BTreeMap::new(),
            unresolved: BTreeMap::new(),
        }
    }

    fn runtime_mesh() -> IrSkeletalMesh {
        let mut mesh = IrSkeletalMesh::new("test");
        for bone in ["Spine1", "Spine2", "Neck", "L Clavicle", "R Clavicle"] {
            mesh.skeleton
                .add_bone(IrBone::new(format!("Bip01 {bone}"), -1));
        }
        mesh
    }

    #[test]
    fn runtime_defaults_use_mesh_identity_and_only_native_triggers() {
        let mesh = runtime_mesh();
        let source = [sample()];
        let mut b = baker(&mesh, &source, vec![direct("Move", 0.)]);
        b.copy("Idle_Rifle", &["Move"], 1.);
        let rules = rules::Rules::personality(&b).unwrap();
        for slot in ["RunF", "DodgeF", "U2_DodgeF", "TurnL", "TurnR"] {
            b.copy(slot, &["Move"], 1.);
        }
        // A spare raw dodge must not override an authored flip.
        let rules = rules.finish(&b).unwrap();
        let uc = rules
            .unrealscript("DemoMesh", "Demo.DemoMesh", "Demo.MySpecies")
            .unwrap();
        assert!(uc.starts_with("class U2AnimRules_DemoMesh extends U2AnimRules;\n\ndefaultproperties\n{\n    MeshPath=\"Demo.DemoMesh\"\n    SpeciesPath=\"Demo.MySpecies\""));
        assert!(uc.contains("Idles(0)=(WeaponIdle=Idle_Rifle,Clip=Idle_Rifle,Weight=1)"));
        assert!(uc.contains("Actions(0)=(Slot=DodgeF,Clip=DodgeF,BlendIn=0,Hold=0,BlendOut=0)"));
        assert!(uc.contains("Actions(1)=(Slot=RunF,Clip=RunF,"));
        assert_eq!(uc.matches("    Turns(").count(), 4);
        assert!(uc.contains("LookCount=0"));
        for bad in ["", "Foo.Bar", "bad-name", "A/B", "é"] {
            assert!(rules.unrealscript(bad, "Demo.DemoMesh", "").is_err());
        }
        b.copy("", &["Move"], 1.);
        assert!(rules::Rules::personality(&b).is_err());
        assert!(!uc.contains("Slot=U2_") && !uc.contains("bPose=True"));
        assert!(rules
            .unrealscript("DemoMesh", "Demo.DemoMesh", "bad\"\n")
            .is_err());
    }

    #[test]
    fn runtime_crouched_turns_use_stock_source_and_timing() {
        let mesh = runtime_mesh();
        let source = [sample()];
        let mut b = baker(&mesh, &source, vec![direct("Crouch", 0.)]);
        for name in ["Crouch_TurnL", "Crouch_TurnR"] {
            b.copy(name, &["Crouch"], 1.);
        }
        let mut rules = rules::Rules::personality(&b).unwrap();
        let mut slots = BTreeMap::new();
        for (name, (_, mut slot)) in b.clips {
            slot.agent = "MercMaleD".into();
            slot.agent_action = "stock".into();
            slot.deviation = true;
            slot.rate = 24.;
            slot.duration_s = 0.75;
            slots.insert(name, slot);
        }
        rules.follow_stock_arms(&slots);
        let json = serde_json::to_value(rules).unwrap();
        let rows = json["actions"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row["agent"], "MercMaleD");
            assert_eq!(row["agent_action"], "stock");
            assert_eq!(row["fps"], 24.);
            assert_eq!(row["duration_s"], 0.75);
        }
    }

    #[test]
    fn runtime_stock_switch_keeps_its_release() {
        let mesh = runtime_mesh();
        let source = [sample()];
        let mut b = baker(&mesh, &source, vec![direct("Move", 0.)]);
        b.gal = gal_actions("action Move { blend 0.4; }");
        b.copy("RunF", &["Move"], 1.);
        b.copy("Weapon_Switch", &["Move"], 1.);
        let mut rules = rules::Rules::personality(&b).unwrap().finish(&b).unwrap();
        let uc = rules.unrealscript("Demo", "Demo.Demo", "").unwrap();
        assert!(
            uc.contains("Slot=Weapon_Switch,Clip=Weapon_Switch,BlendIn=0.4,Hold=0,BlendOut=0.4")
        );
        b.clips.get_mut("Weapon_Switch").unwrap().1.deviation = true;
        let slots = b.clips.into_iter().map(|(k, (_, s))| (k, s)).collect();
        rules.follow_stock_arms(&slots);
        let json = serde_json::to_value(&rules).unwrap();
        assert_eq!(json["actions"][1]["sequence"], "Weapon_Switch");
        assert_eq!(json["actions"][1]["blend_out_s"], f64::from(0.12_f32));
        let uc = rules.unrealscript("Demo", "Demo.Demo", "").unwrap();
        assert!(uc.contains(
            "Slot=Weapon_Switch,Clip=Weapon_Switch,BlendIn=0.07538,Hold=0,BlendOut=0.12"
        ));
    }

    #[test]
    fn runtime_duck_walk_hold_is_upper_body() {
        let mesh = runtime_mesh();
        let source = [sample()];
        let mut b = baker(&mesh, &source, vec![direct("U_N_LG_DuckWalkFire", 0.)]);
        b.copy("U2_LG_DuckWalk", &["U_N_LG_DuckWalkFire"], 1.);
        let rules = rules::Rules::personality(&b).unwrap().finish(&b).unwrap();
        let json = serde_json::to_value(&rules).unwrap();
        assert_eq!(json["actions"][0]["upper_body"], true);
        let uc = rules.unrealscript("Demo", "Demo.Demo", "").unwrap();
        assert!(uc.contains("Stance=CrouchWalk,Clip=U2_LG_DuckWalk,"));
    }

    #[test]
    fn heavy_armor_rows_need_its_agent_and_turning_action() {
        let mesh = runtime_mesh();
        let source = [sample()];
        let make = |agent: &'static str, gal: &'static str| {
            let mut b = baker(&mesh, &source, vec![direct("U_N_LG_Fire", 0.)]);
            b.agent = agent;
            b.gal = gal_actions(gal);
            for slot in [
                "Idle_Rifle",
                "TurnL",
                "TurnR",
                "Rifle_Aimed",
                "U2_Rifle_AimedStill",
                "U2_LG_AmbientAlert",
                "U2_LG_AmbientAlertRun",
                "U2_LG_DuckWalk",
            ] {
                b.copy(slot, &["U_N_LG_Fire"], 1.);
            }
            let rules = rules::Rules::personality(&b).unwrap().finish(&b).unwrap();
            rules.unrealscript("Demo", "Demo.Demo", "").unwrap()
        };
        let turning = "action A_S_Turning { blend 0.2; set AnimUpper {} }";
        let heavy = make("HeavyArmorAnimsAgent.gem", turning);
        assert_eq!(heavy, make("heavyarmorAnimsAgent.gem", turning));
        assert_eq!(heavy.matches("    Holds(").count(), 4);
        assert!(!heavy.contains("Stance=Walk") && !heavy.contains("Stance=Crouch"));
        assert_eq!(heavy.matches("bClearUpper=True").count(), 4);
        assert!(heavy.contains(",StillClip=U2_Rifle_AimedStill,StillBlendIn="));
        let normal = make("ArmorAnimsAgent.gem", "action A_S_Still { blend 0.3; }");
        assert_eq!(normal.matches("    Holds(").count(), 5);
        assert!(normal.contains("Stance=CrouchWalk") && !normal.contains("bClearUpper"));
    }

    #[test]
    fn parent_clock_and_fractional_offsets_survive_resolution() {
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
        assert!((seq.rate - 8.4).abs() < 1e-5);
        assert_eq!(seq.tracks[0].translations[0][0], 1.75);
        assert_eq!(seq.tracks[0].translations[2][0], 0.75);
        let report = serde_json::to_value(info).unwrap();
        assert_eq!(report["start_frame"], 1);
        assert_eq!(report["start_frame_exact"], 1.75);
    }

    #[test]
    fn parity_detects_wrong_clock_phase_and_joint_keys_in_serialized_psa() {
        use crate::export::psa::export_psa;
        let mut mesh = IrSkeletalMesh::new("test");
        mesh.skeleton.add_bone(IrBone::new("Bip01 Spine1", -1));
        let source = [sample()];
        let mut b = baker(&mesh, &source, vec![direct("run", 1.)]);
        b.copy("RunF", &["run"], -0.89);
        let reference = parity::Reference::capture(&b).unwrap();
        let (clean, info) = b.clips.remove("RunF").unwrap();
        let check = |seq: IrAnimSequence| {
            let mut slots = BTreeMap::from([("RunF".into(), info.clone())]);
            let bytes = export_psa(&mesh.skeleton, &[seq]).unwrap();
            reference.measure(&bytes, &mut slots).unwrap();
            serde_json::to_value(&slots["RunF"].parity).unwrap()
        };
        assert_eq!(check(clean.clone())["passed"], true);
        let mut slow = clean.clone();
        slow.rate = 18.69;
        for (i, t) in slow.tracks[0].times.iter_mut().enumerate() {
            *t = i as f32 / slow.rate;
        }
        let m = check(slow);
        assert_eq!(m["passed"], false);
        assert!(m["mean_position_error_uu"].as_f64().unwrap() > 0.1);
        let mut phase = clean.clone();
        phase.tracks[0].rotations.rotate_left(1);
        assert_eq!(check(phase)["passed"], false);
        let mut shifted = clean;
        shifted.tracks[0].translations[1][2] += 4.;
        let bad = check(shifted);
        assert_eq!(bad["passed"], false);
        assert_eq!(bad["max_position_error_uu"], 4.);
        assert_eq!(bad["mean_position_error_uu"], 1.);
    }

    #[test]
    fn parity_uses_the_output_frame_interval_for_held_exits() {
        use crate::export::psa::export_psa;
        let mut mesh = IrSkeletalMesh::new("test");
        mesh.skeleton.add_bone(IrBone::new("Bip01 Spine1", -1));
        let mut source = [sample()];
        source[0].tracks[0].rotations.clear();
        let mut b = baker(&mesh, &source, vec![direct("idle", 0.), direct("pose", 1.)]);
        b.copy("Idle_Rifle", &["idle"], 1.);
        b.copy("DodgeF", &["pose"], 1.);
        let reference = parity::Reference::capture(&b).unwrap();
        let (idle, base) = b.clips.remove("Idle_Rifle").unwrap();
        let (mut seq, mut info) = b.clips.remove("DodgeF").unwrap();
        info.base = Some("Idle_Rifle".into());
        info.envelope = Some(Envelope {
            blend_in_s: 0.2,
            hold_s: 0.2,
            blend_out_s: 0.2,
        });
        info.rate = 10.;
        seq.rate = info.rate;
        seq.num_frames = 6;
        seq.tracks[0].times = (0..6).map(|i| i as f32 / 10.).collect();
        seq.tracks[0].translations = [0., 0.5, 1., 1., 0.5, 0.].map(|x| [x, 0., 0.]).into();
        let bytes = export_psa(&mesh.skeleton, &[idle, seq]).unwrap();
        let mut slots = BTreeMap::from([("Idle_Rifle".into(), base), ("DodgeF".into(), info)]);
        reference.measure(&bytes, &mut slots).unwrap();
        assert!(slots["DodgeF"].parity.as_ref().unwrap().passed);
    }

    #[test]
    fn parity_requires_a_real_measurement_and_fails_closed() {
        let mesh = IrSkeletalMesh::new("test");
        let source = [sample()];
        let b = baker(&mesh, &source, vec![direct("run", 0.)]);
        let (_, mut slot) = b.resolve("run", 1., true).unwrap();
        let mut report = BakeReport {
            agent: "test".into(),
            donor_agent: None,
            slots: BTreeMap::new(),
            parity_passed: false,
            measured_slots: 0,
            deviation_skipped: 0,
            reparent: reparent::Audit::default(),
            mesh_rescale: 1.,
            stock_held: false,
            aim_share: stance::ARMOR_AIM,
            unresolved: BTreeMap::new(),
            keep_rules: Default::default(),
        };
        assert!(report.require_parity().is_err());
        slot.deviation = true;
        report.slots.insert("HitF".into(), slot.clone());
        assert!(report.require_parity().is_err());
        assert_eq!(report.deviation_skipped, 1);
        slot.deviation = false;
        report.slots.insert("RunF".into(), slot.clone());
        assert!(report.require_parity().is_err());
        slot.parity = Some(parity::Measurement::default());
        report.slots.insert("RunF".into(), slot);
        assert!(report
            .require_parity()
            .unwrap_err()
            .to_string()
            .contains("RunF"));
        assert!(!report.parity_passed);
    }

    #[test]
    fn parity_rejects_invalid_clocks_dependencies_bind_and_skips() {
        use crate::export::psa::export_psa;
        let mut mesh = IrSkeletalMesh::new("test");
        for (i, bone) in ["root", "Bip01 Spine1", "child"].iter().enumerate() {
            mesh.skeleton.add_bone(IrBone::new(*bone, i as i32 - 1));
        }
        let source = [sample()];
        let mut b = baker(&mesh, &source, vec![direct("run", 0.)]);
        b.copy("RunF", &["run"], 1.);
        let reference = parity::Reference::capture(&b).unwrap();
        let (seq, info) = b.clips.remove("RunF").unwrap();
        let export =
            |skel: &crate::ir::IrSkeleton| export_psa(skel, std::slice::from_ref(&seq)).unwrap();
        let bytes = export(&mesh.skeleton);
        let check = |data: &[u8], slot: Slot| {
            reference.measure(data, &mut BTreeMap::from([("RunF".into(), slot)]))
        };
        check(&bytes, info.clone()).unwrap();
        let mut bad = info.clone();
        bad.base = Some("missing".into());
        assert!(check(&bytes, bad).is_err());
        let mut bad = info.clone();
        bad.playback[0].bone_frames = "missing".into();
        assert!(check(&bytes, bad).is_err());
        let mut bad = info.clone();
        bad.playback[0].script_fps = 0.;
        assert!(check(&bytes, bad).is_err());
        let mut bad = info.clone();
        bad.playback.clear();
        assert!(check(&bytes, bad.clone()).is_err());
        bad.deviation = true;
        bad.agent_action = "stock".into();
        bad.reason = Some("unexpected stock run".into());
        assert!(check(&bytes, bad).is_err());
        let mut wrong = mesh.skeleton.clone();
        wrong.bones[2].parent = 0;
        assert!(check(&export(&wrong), info.clone()).is_err());
        let mut wrong = mesh.skeleton.clone();
        wrong.bones[1].bind_translation[0] += 1.;
        assert!(check(&export(&wrong), info.clone()).is_err());
        let header = bytes.windows(8).position(|w| w == b"ANIMINFO").unwrap() + 32;
        for offset in [152, 164] {
            let mut invalid = bytes.clone();
            invalid[header + offset..header + offset + 4].fill(0);
            assert!(check(&invalid, info.clone()).is_err());
        }
    }

    #[test]
    fn socket_hangs_the_rifle_grip_between_the_aiming_fingers() {
        let aim = |mount: bool, left: V3| {
            let mut ch = IrCharacter::new("hand");
            let mut hand = IrBone::new("Bip01 R Hand", -1);
            hand.bind_translation = [10., 10., 40.];
            hand.bind_rotation = rotator_quat([0, 16384, 0]);
            ch.skeleton.add_bone(hand);
            for (name, at) in [("Finger01", [0., 4., 2.]), ("Finger21", [0., 4., -2.])] {
                let mut finger = IrBone::new(format!("Bip01 R {name}"), 0);
                finger.bind_translation = at;
                ch.skeleton.add_bone(finger);
            }
            let mut support = IrBone::new("Bip01 L Finger21", -1);
            support.bind_translation = left;
            ch.skeleton.add_bone(support);
            if mount {
                ch.skeleton.add_bone(IrBone::new("handpointR02", 0));
            }
            ch.animations.push(IrAnimSequence::new("Idle_Rifle"));
            ch.sync_mesh_skeleton();
            let mut tags = vec![];
            weapon_socket(&mut ch, &mut tags).unwrap();
            weapon_socket(&mut ch, &mut tags).unwrap();
            assert_eq!(tags.len(), 1);
            assert_eq!(
                (tags[0].tag.as_str(), tags[0].rot),
                ("righthand", Some((128, 64, 64)))
            );
            ch
        };
        for mount in [true, false] {
            let ch = aim(mount, [0., 500., 0.]);
            let rig = Rig::new(&ch.mesh);
            let pose = rig.globals_at(None, 0.);
            let socket = rig.bone("ut_righthand").unwrap();
            assert_eq!(
                rig.parents[socket] as usize,
                rig.bone(if mount {
                    "handpointR02"
                } else {
                    "Bip01 R Hand"
                })
                .unwrap()
            );
            let rot = rig.bone_rot_pawn(&pose, socket);
            let (forward, up) = (qrot(rot, [0., 0., -1.]), qrot(rot, [0., 1., 0.]));
            let right = qrot(rot, [-1., 0., 0.]);
            // The handpoint turned with the hand: its +Y now faces pawn -X.
            let barrel = if mount { [-1., 0., 0.] } else { [1., 0., 0.] };
            assert!(len(sub(forward, barrel)) < 1e-5, "{mount} {forward:?}");
            assert!(len(sub(up, [0., 0., 1.])) < 1e-5);
            // RelativeLocation (20,-5,0) at mesh scale 1, grip (-5.4,0,-0.9).
            let grip = add(
                rig.bone_pawn(&pose, socket),
                add(
                    add(scale(forward, 14.6), scale(right, -5.)),
                    scale(up, -0.9),
                ),
            );
            let pinch = scale(
                add(
                    rig.bone_pawn(&pose, rig.bone("Bip01 R Finger01").unwrap()),
                    rig.bone_pawn(&pose, rig.bone("Bip01 R Finger21").unwrap()),
                ),
                0.5,
            );
            assert!(len(sub(grip, pinch)) < 1e-4, "{mount} {grip:?} {pinch:?}");
        }
        // A left hand near the foregrip takes half of what is left.
        let alone = aim(false, [0., 500., 0.]).skeleton.bones[4].bind_translation;
        let held = {
            let ch = aim(false, [0., 500., 0.]);
            let rig = Rig::new(&ch.mesh);
            let pinch = rig.bone_pawn(&rig.globals_at(None, 0.), 1);
            let fore = add(pinch, [16.2, 0., -2. - 1.02]);
            aim(false, add(fore, [4., 0., 0.])).skeleton.bones[4].bind_translation
        };
        assert!(
            (len(sub(alone, held)) - 2.).abs() < 1e-3,
            "{alone:?} {held:?}"
        );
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
            donor_agent: None,
            parity_passed: false,
            measured_slots: 0,
            deviation_skipped: 0,
            slots: BTreeMap::new(),
            reparent: reparent::Audit::default(),
            mesh_rescale: 1.,
            stock_held: false,
            aim_share: stance::ARMOR_AIM,
            unresolved: b.unresolved,
            keep_rules: Default::default(),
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
    fn standing_script_is_the_first_plain_clip_of_the_still_action() {
        let gal = r#"
action A_Walk { script "Walk01"; }
action A_Still
{
    choose
    {
        chance 4 { script "Idle04"; }
        chance 1 { script "Idle05"; }
    }
}
"#;
        assert_eq!(standing_script(gal).as_deref(), Some("Idle04"));
        assert_eq!(standing_script(r#"action A_Walk { script "W"; }"#), None);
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
