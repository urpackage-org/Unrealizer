// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! A port's own voice: taunts and team orders (`xVoicePack`), and pain,
//! death, jump and landing sounds (`xPawnSoundGroup`), built into the port's
//! package at stock UT2004 loudness.
//!
//! The input is a [`VoiceSpec`] (JSON): the sounds as WAV files, the voice
//! pack's `defaultproperties` lines (with `@Name` for a sound), and the
//! effort sounds per UT2004 `ESoundType`. `scripts/port_voice_spec.py` writes
//! specs from each source game's voice mapping.
//!
//! Loudness: every clip gets its own gain so its active RMS (mean power of
//! 50 ms windows above -50 dBFS, the measure `portcheck` uses) equals the
//! median of stock UT2004 clips in the same role, measured from the install
//! on every run, with a 3 ms look-ahead peak limiter at -0.3 dBFS.
//!
//! Output:
//! - `System/<Pkg>.int` registers the voice class in the voice menu.
//! - `Sounds/<Name>.wav` + `#exec AUDIO IMPORT` lines (group = role).
//! - `<Pkg>Voice` (`XGame.xVoicePack`), `<Pkg>SoundGroup` (extends the
//!   species' stock group; overrides `GetSound`/`GetHitSound`/
//!   `GetDeathSound`, so any effort the spec leaves out stays stock), and
//!   `<Pkg>Species` (extends the port's stock species; only voice and sound
//!   group change).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{ParseError, Result};

fn bad(message: String) -> ParseError {
    ParseError::InvalidData { offset: 0, message }
}

/// One sound of a voice spec.
#[derive(Debug, Clone, Deserialize)]
pub struct VoiceSound {
    /// 8- or 16-bit PCM WAV file ...
    #[serde(default)]
    pub wav: Option<PathBuf>,
    /// ... or a sound object (`Name` or `Group.Name`) in a `.uax`/`.u`.
    #[serde(default)]
    pub package: Option<PathBuf>,
    #[serde(default)]
    pub object: Option<String>,
    /// `voice`, `pain`, `death`, `jump`, `land`, `gasp`, `drown`, `dodge`
    /// or `body`: sets the stock loudness it is matched to and its group.
    pub role: String,
}

/// A port's voice: see the module docs.
#[derive(Debug, Clone, Deserialize)]
pub struct VoiceSpec {
    /// Name in the voice menu.
    pub voice_name: String,
    /// `male` or `female` (`VoiceGender`).
    #[serde(default)]
    pub gender: Option<String>,
    pub sounds: BTreeMap<String, VoiceSound>,
    /// `xVoicePack` defaultproperties lines; `@Name` is replaced by the
    /// sound reference.
    #[serde(default)]
    pub voice: Vec<String>,
    /// Voice pack class to extend (default `XGame.xVoicePack`; a stock
    /// voice such as `XGame.MercFemaleVoice` when only effort sounds change).
    #[serde(default)]
    pub voice_base: Option<String>,
    /// `ESoundType` name without `EST_` (`Land`, `Jump`, `Gasp`, ...), plus
    /// `Pain` and `Death`, to sound names (one picked at random).
    #[serde(default)]
    pub efforts: BTreeMap<String, Vec<String>>,
    /// Effects the character's code drives (footsteps, jump/landing
    /// particles, breath, gibs, spawn-in, body FX), hooked into its species.
    #[serde(default)]
    pub fx: Option<FxSpec>,
}

/// The source game's ragdoll for a port's own `.ka`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RagdollSource {
    /// The source game's `.ka` file.
    pub ka: PathBuf,
    /// Asset in it (e.g. UC2 `Lauren`, UC1 `Female2`).
    pub asset: String,
    /// First bone of each extra chain that flops on death (hair, cloth).
    #[serde(default)]
    pub chains: Vec<String>,
    /// Unreal II: the `.gem` with the skeleton the ragdoll was made for
    /// (default: the ragdoll's own file, if it holds one).
    #[serde(default)]
    pub skeleton: Option<PathBuf>,
}

/// Character effect code: statements added to the port species' `Setup`,
/// running the effect classes of an existing UT2004 package (a release
/// pack's FX package); classes that only work for the pack's own mesh are
/// copied into the port package and pointed at the port's mesh.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FxSpec {
    /// Code packages the effects live in; `#exec OBJ LOAD`ed by the port.
    #[serde(default)]
    pub packages: Vec<FxPackage>,
    /// Build the port its own ragdoll from the source game's (`ka.rs`).
    #[serde(default)]
    pub ragdoll_source: Option<RagdollSource>,
    /// Karma ragdoll the pack's record uses (`Ragdoll=` in its `.upl`); the
    /// stock one does not fit a source skeleton and crashes Karma on death.
    #[serde(default)]
    pub ragdoll: Option<String>,
    /// Extra species `defaultproperties` lines (e.g. `GibGroup="Pkg.Group"`).
    #[serde(default)]
    pub species_defaults: Vec<String>,
    /// `local` declarations for `Setup`.
    #[serde(default)]
    pub locals: Vec<String>,
    /// Statements run in `Setup` after the stock species' own.
    #[serde(default)]
    pub setup: Vec<String>,
    /// Classes to copy into the port package (renamed `<Pkg>_<Name>`).
    #[serde(default)]
    pub copy: Vec<FxCopy>,
    /// Footstep sounds (spec sound names or `Sound'..'` references) for
    /// every surface, picked at random per step: for games whose footsteps
    /// do not depend on the floor (UT99 plays one of three on any surface).
    #[serde(default)]
    pub footsteps: Vec<String>,
    /// Exact text replacements on copied classes and setup, after renaming
    /// (`%MESH%` = the port mesh, `%PKG%` = the port package).
    #[serde(default)]
    pub replace: Vec<(String, String)>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FxPackage {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FxCopy {
    pub file: PathBuf,
    /// Package the class was built into (its imported resources live there).
    pub package: String,
}

/// Rewrite UnrealScript `text` for the port: copied classes renamed. Other
/// classes stay bare names: `ucc` finds them in the `OBJ LOAD`ed packages
/// (it rejects package-qualified types in declarations).
fn fx_rewrite(text: &str, copied: &BTreeMap<String, String>) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len() + 64);
    let mut i = 0;
    let mut in_str = false;
    while i < b.len() {
        let c = text[i..].chars().next().unwrap();
        if c == '"' {
            in_str = !in_str;
        }
        if !in_str && (c.is_ascii_alphabetic() || c == '_') {
            let start = i;
            while i < b.len() && ((b[i] as char).is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let word = &text[start..i];
            let prev = text[..start].chars().next_back();
            let key = word.to_ascii_lowercase();
            if prev == Some('.') {
                out.push_str(word);
            } else if let Some(new) = copied.get(&key) {
                out.push_str(new);
            } else {
                out.push_str(word);
            }
            continue;
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Port-package copy of one FX class: renamed, resources it imported
/// pointed at its original package (their `#exec ... IMPORT` dropped).
fn fx_copy_class(src: &str, source_pkg: &str, copied: &BTreeMap<String, String>) -> String {
    let mut imported: Vec<(String, Option<String>)> = Vec::new();
    let mut kept = String::new();
    for line in src.lines() {
        let t = line.trim_start().to_ascii_lowercase();
        if t.starts_with("#exec") && t.contains(" import ") {
            let field = |k: &str| {
                line.split_whitespace()
                    .find_map(|w| {
                        let (key, value) = w.split_once('=')?;
                        key.eq_ignore_ascii_case(k).then_some(value)
                    })
                    .map(str::to_string)
            };
            if let Some(n) = field("NAME") {
                imported.push((n, field("GROUP")));
            }
            continue;
        }
        kept.push_str(line);
        kept.push('\n');
    }
    for (n, g) in &imported {
        let full = match g {
            Some(g) => format!("{source_pkg}.{g}.{n}"),
            None => format!("{source_pkg}.{n}"),
        };
        kept = kept.replace(&format!("'{n}'"), &format!("'{full}'"));
    }
    fx_rewrite(&kept, copied)
}

impl VoiceSpec {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        serde_json::from_str(&text).map_err(|e| bad(format!("voice spec {}: {e}", path.display())))
    }
}

const EFFORTS: [&str; 10] = [
    "Land",
    "CorpseLanded",
    "HitUnderWater",
    "Jump",
    "LandGrunt",
    "Gasp",
    "Drown",
    "BreatheAgain",
    "Dodge",
    "DoubleJump",
];

/// Stock UT2004 sound packages (and group) measured per role.
const STOCK_ROLE_SOURCES: &[(&str, &str, Option<&str>)] = &[
    ("voice", "MercMaleTaunts", None),
    ("voice", "MercFemaleTaunts", None),
    ("voice", "AlienMaleTaunts", None),
    ("pain", "PlayerSounds", Some("BHitCries")),
    ("death", "NewDeath", None),
    ("jump", "PlayerSounds", Some("JumpSounds")),
    ("body", "PlayerSounds", Some("ImpactSounds")),
    ("step", "PlayerSounds", Some("BFootsteps")),
];

/// Which stock role a pack role is levelled against.
fn stock_role(role: &str) -> &str {
    match role {
        "dodge" | "land" => "jump",
        "drown" | "gasp" => "pain",
        "taunt" => "voice",
        r => r,
    }
}

/// Stock species class -> its sound group, by sex.
fn stock_sound_group(species: &str, female: bool) -> &'static str {
    let s = species.to_ascii_lowercase();
    let pick = |m: &'static str, f: &'static str| if female { f } else { m };
    if s.ends_with("species_bot") {
        "XGame.xBotSoundGroup"
    } else if s.ends_with("species_jugg") {
        pick("XGame.xJuggMaleSoundGroup", "XGame.xJuggFemaleSoundGroup")
    } else if s.ends_with("species_alien") || s.contains("skaarj") {
        pick("XGame.xAlienMaleSoundGroup", "XGame.xAlienFemaleSoundGroup")
    } else if s.ends_with("species_egypt") {
        pick("XGame.xEgyptMaleSoundGroup", "XGame.xEgyptFemaleSoundGroup")
    } else if s.ends_with("species_night") {
        pick("XGame.xNightMaleSoundGroup", "XGame.xNightFemaleSoundGroup")
    } else {
        pick("XGame.xMercMaleSoundGroup", "XGame.xMercFemaleSoundGroup")
    }
}

// ------------------------------------------------------------------ audio

struct Pcm {
    rate: u32,
    channels: u16,
    /// Interleaved, -1..1.
    samples: Vec<f32>,
}

fn parse_wav(b: &[u8]) -> Option<Pcm> {
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return None;
    }
    let mut i = 12;
    let (mut fmt, mut data): (Option<&[u8]>, Option<&[u8]>) = (None, None);
    while i + 8 <= b.len() {
        let sz = u32::from_le_bytes(b[i + 4..i + 8].try_into().ok()?) as usize;
        let rest = &b[i + 8..];
        let body = match rest.get(..sz) {
            Some(body) => body,
            // Piped ffmpeg output leaves the data length unknown.
            None if &b[i..i + 4] != b"data" || sz == u32::MAX as usize => rest,
            None => return None,
        };
        match &b[i..i + 4] {
            b"fmt " => fmt = Some(body),
            b"data" => data = Some(body),
            _ => {}
        }
        i += 8 + sz + (sz & 1);
    }
    let (fmt, data) = (fmt?, data?);
    if fmt.len() < 16 || u16::from_le_bytes([fmt[0], fmt[1]]) != 1 {
        return None;
    }
    let channels = u16::from_le_bytes([fmt[2], fmt[3]]);
    let bits = u16::from_le_bytes([fmt[14], fmt[15]]);
    if channels == 0
        || !matches!(bits, 8 | 16)
        || !data
            .len()
            .is_multiple_of(channels as usize * (bits as usize / 8))
    {
        return None;
    }
    let rate = u32::from_le_bytes(fmt[4..8].try_into().ok()?);
    let samples = match bits {
        8 => data.iter().map(|&x| (x as f32 - 128.0) / 128.0).collect(),
        16 => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c) as f32 / 32768.0)
            .collect(),
        _ => return None,
    };
    Some(Pcm {
        rate,
        channels,
        samples,
    })
}

fn write_wav16(p: &Pcm) -> Vec<u8> {
    let data_len = p.samples.len() * 2;
    let mut out = Vec::with_capacity(44 + data_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&p.channels.to_le_bytes());
    out.extend_from_slice(&p.rate.to_le_bytes());
    out.extend_from_slice(&(p.rate * p.channels as u32 * 2).to_le_bytes());
    out.extend_from_slice(&(p.channels * 2).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    for s in &p.samples {
        let v = (s * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Active RMS in dBFS: mean power of 50 ms windows (mono mix) above -50 dBFS.
fn active_rms_db(p: &Pcm) -> f32 {
    let ch = p.channels as usize;
    let mono: Vec<f32> = p
        .samples
        .chunks(ch)
        .map(|f| f.iter().sum::<f32>() / ch as f32)
        .collect();
    let win = ((p.rate as f32) * 0.05).max(1.0) as usize;
    let gate = 10f64.powf(-5.0);
    let active: Vec<f64> = mono
        .chunks(win)
        .map(|w| w.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / w.len() as f64)
        .filter(|&pw| pw > gate)
        .collect();
    if active.is_empty() {
        return -120.0;
    }
    (10.0 * (active.iter().sum::<f64>() / active.len() as f64).log10()) as f32
}

const CEILING: f32 = 0.966_051; // -0.3 dBFS

/// Look-ahead peak limiter: 3 ms look-ahead/attack, 60 ms release.
fn limit(p: &mut Pcm) {
    let ch = p.channels as usize;
    let frames = p.samples.len() / ch;
    let la = ((p.rate as f32) * 0.003).max(1.0) as usize;
    let fpeak: Vec<f32> = (0..frames)
        .map(|f| {
            p.samples[f * ch..f * ch + ch]
                .iter()
                .fold(0f32, |m, s| m.max(s.abs()))
        })
        .collect();
    let rel = (-1.0 / (p.rate as f32 * 0.06)).exp();
    let mut cur = 1.0f32;
    for f in 0..frames {
        let peak = fpeak[f..(f + la + 1).min(frames)]
            .iter()
            .fold(0f32, |m, s| m.max(*s));
        let want = (CEILING / peak.max(1e-9)).min(1.0);
        cur = if want < cur {
            want
        } else {
            want + (cur - want) * rel
        };
        for s in &mut p.samples[f * ch..f * ch + ch] {
            *s *= cur;
        }
    }
}

/// Gain so the clip's active RMS is `target_db`, limited; re-aimed because
/// limiting lowers the RMS. Silent clips are left alone.
fn level_to(p: &mut Pcm, target_db: f32) {
    if active_rms_db(p) <= -119.0 {
        return;
    }
    limit(p);
    for _ in 0..12 {
        let gain = target_db - active_rms_db(p);
        let peak = p.samples.iter().fold(0f32, |m, s| m.max(s.abs()));
        if gain.abs() < 0.2 && peak <= CEILING + 1e-6 {
            break;
        }
        let g = 10f32.powf(gain.min(18.0) / 20.0);
        for s in &mut p.samples {
            *s *= g;
        }
        limit(p);
    }
    for s in &mut p.samples {
        *s = s.clamp(-1.0, 32767.0 / 32768.0);
    }
}

/// WAV bytes of one spec sound, and a label for errors.
fn sound_bytes(
    s: &VoiceSound,
    cache: &mut HashMap<PathBuf, (crate::package::Package, Vec<u8>)>,
) -> Result<(Vec<u8>, String)> {
    if let Some(w) = &s.wav {
        let b = std::fs::read(w).map_err(|e| bad(format!("{}: {e}", w.display())))?;
        return Ok((b, w.display().to_string()));
    }
    let (Some(p), Some(obj)) = (&s.package, &s.object) else {
        return Err(bad("voice sound needs `wav` or `package` + `object`".into()));
    };
    if !cache.contains_key(p) {
        let data = std::fs::read(p).map_err(|e| bad(format!("{}: {e}", p.display())))?;
        let pkg = crate::package::Package::parse(&data)?;
        cache.insert(p.clone(), (pkg, data));
    }
    let (pkg, data) = &cache[p];
    let (group, name) = match obj.rsplit_once('.') {
        Some((g, n)) => (Some(g.rsplit('.').next().unwrap_or(g)), n),
        None => (None, obj.as_str()),
    };
    let idx = crate::assets::sound::sound_exports(pkg)
        .into_iter()
        .find(|&i| {
            let e = &pkg.exports[i];
            e.object_name.eq_ignore_ascii_case(name)
                && group.is_none_or(|g| match e.outer {
                    crate::package::ObjectRef::Export(o) => pkg
                        .exports
                        .get(o as usize)
                        .is_some_and(|x| x.object_name.eq_ignore_ascii_case(g)),
                    _ => false,
                })
        })
        .ok_or_else(|| bad(format!("{}: no sound {obj}", p.display())))?;
    let snd = crate::assets::sound::read_sound_export(pkg, idx, data, None)?;
    Ok((snd.data, format!("{}:{obj}", p.display())))
}

/// Median active RMS per stock role, read from the install's `Sounds/`.
pub fn stock_role_targets(ut2004_root: &Path) -> BTreeMap<String, f32> {
    let mut by_role: BTreeMap<String, Vec<f32>> = BTreeMap::new();
    for &(role, pkg_name, group) in STOCK_ROLE_SOURCES {
        let path = ut2004_root.join("Sounds").join(format!("{pkg_name}.uax"));
        let Ok(data) = std::fs::read(&path) else {
            continue;
        };
        let Ok(pkg) = crate::package::Package::parse(&data) else {
            continue;
        };
        for idx in crate::assets::sound::sound_exports(&pkg) {
            let e = &pkg.exports[idx];
            if let Some(g) = group {
                let outer = match e.outer {
                    crate::package::ObjectRef::Export(i) => pkg
                        .exports
                        .get(i as usize)
                        .map(|o| o.object_name.clone())
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                if !outer.eq_ignore_ascii_case(g) {
                    continue;
                }
            }
            let Ok(snd) = crate::assets::sound::read_sound_export(&pkg, idx, &data, None) else {
                continue;
            };
            if let Some(pcm) = parse_wav(&snd.data) {
                let db = active_rms_db(&pcm);
                if db > -119.0 {
                    by_role.entry(role.to_string()).or_default().push(db);
                }
            }
        }
    }
    by_role
        .into_iter()
        .filter_map(|(k, mut v)| {
            if v.is_empty() {
                return None;
            }
            v.sort_by(|a, b| a.total_cmp(b));
            Some((k, v[v.len() / 2]))
        })
        .collect()
}

// --------------------------------------------------------------- classes

/// Files and record changes for a port's voice.
pub struct VoiceBuild {
    pub files: HashMap<PathBuf, Vec<u8>>,
    /// `Species=` value for the player record.
    pub species: String,
    /// `VoiceClass=` value for the player record.
    pub voice_class: String,
    /// `#exec AUDIO IMPORT` lines for the package's main `.uc` (imported
    /// before any class that refers to the sounds is compiled).
    pub imports: String,
    pub notes: Vec<String>,
}

/// UnrealScript-safe object name.
fn obj_name(s: &str) -> String {
    let mut o: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if o.chars().next().is_none_or(|c| c.is_ascii_digit()) {
        o.insert(0, 'S');
    }
    o
}

fn group_for(role: &str) -> &'static str {
    match role {
        "voice" | "taunt" => "Voice",
        "pain" => "Pain",
        "death" => "Death",
        "jump" => "Jump",
        "land" => "Land",
        "gasp" => "Gasp",
        "drown" => "Drown",
        "dodge" => "Dodge",
        "body" => "Body",
        "step" => "Step",
        _ => "Misc",
    }
}

/// Link-gun deaths normally swap in a stock skeleton. Karma would then
/// try to drive the port's bones on that skeleton and assert.
pub(super) fn species_setup(pkg: &str, locals: &str, setup: &str) -> String {
    format!(
        "simulated static function bool Setup(xPawn P, xUtil.PlayerRecord rec)\n{{\n{locals}    if (!Super.Setup(P, rec))\n        return false;\n{setup}    if (P.RagdollOverride ~= \"{pkg}\")\n        P.SkeletonMesh = None;\n    return true;\n}}\n"
    )
}

/// Build the voice of package `pkg` whose stock species is `species`.
pub fn build_voice(
    spec: &VoiceSpec,
    pkg: &str,
    species: &str,
    female: bool,
    ut2004_root: Option<&Path>,
) -> Result<VoiceBuild> {
    let targets = ut2004_root.map(stock_role_targets).unwrap_or_default();
    let mut files = HashMap::new();
    let mut notes = Vec::new();
    let mut refs: BTreeMap<String, String> = BTreeMap::new();
    let mut imports = String::new();
    let mut levelled = 0;
    let mut pkg_cache: HashMap<PathBuf, (crate::package::Package, Vec<u8>)> = HashMap::new();
    let reserved: HashSet<_> = spec
        .sounds
        .keys()
        .map(|n| obj_name(n).to_ascii_lowercase())
        .collect();
    let mut used = HashSet::new();
    for (name, s) in &spec.sounds {
        let (bytes, what) = sound_bytes(s, &mut pkg_cache)?;
        let mut pcm =
            parse_wav(&bytes).ok_or_else(|| bad(format!("{what}: not 8/16-bit PCM WAV")))?;
        if let Some(t) = targets.get(stock_role(&s.role)) {
            level_to(&mut pcm, *t);
            levelled += 1;
        }
        let mut obj = obj_name(name);
        if !used.insert(obj.to_ascii_lowercase()) {
            // Leave later, non-colliding source names available.
            for suffix in 2.. {
                let candidate = format!("{obj}_{suffix}");
                let key = candidate.to_ascii_lowercase();
                if !reserved.contains(&key) && used.insert(key) {
                    obj = candidate;
                    break;
                }
            }
        }
        let group = group_for(&s.role);
        files.insert(
            PathBuf::from(format!("{pkg}/Sounds/{obj}.wav")),
            write_wav16(&pcm),
        );
        let _ = writeln!(
            imports,
            "#exec AUDIO IMPORT FILE=Sounds\\{obj}.wav NAME={obj} PACKAGE={pkg} GROUP={group}"
        );
        refs.insert(name.clone(), format!("Sound'{pkg}.{group}.{obj}'"));
    }
    notes.push(format!(
        "voice \"{}\": {} sounds, {levelled} levelled to stock UT2004 loudness by role ({})",
        spec.voice_name,
        spec.sounds.len(),
        targets
            .iter()
            .map(|(k, v)| format!("{k} {v:.1} dBFS"))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    let sub = |line: &str| -> String {
        // Replace @Name (longest names first so prefixes don't clash).
        let mut out = String::new();
        let mut rest = line;
        while let Some(at) = rest.find('@') {
            out.push_str(&rest[..at]);
            let tail = &rest[at + 1..];
            let end = tail
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'))
                .unwrap_or(tail.len());
            let key = &tail[..end];
            match refs.get(key) {
                Some(r) => out.push_str(r),
                None => {
                    out.push('@');
                    out.push_str(key);
                }
            }
            rest = &tail[end..];
        }
        out.push_str(rest);
        out
    };

    // Stock sound packages the spec points at (not copied) must be loaded
    // before the classes that name them compile.
    let mut stock_pkgs: Vec<String> = spec
        .voice
        .iter()
        .chain(spec.efforts.values().flatten())
        .flat_map(|t| t.match_indices("Sound'").map(move |(i, _)| &t[i + 6..]))
        .filter_map(|r| r.split(['.', '\'']).next())
        .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case(pkg))
        .map(str::to_string)
        .collect();
    stock_pkgs.sort_by_key(|p| p.to_ascii_lowercase());
    stock_pkgs.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    let loads: String = stock_pkgs
        .iter()
        .map(|p| format!("#exec OBJ LOAD FILE={p}.uax\n"))
        .collect::<String>()
        + if stock_pkgs.is_empty() { "" } else { "\n" };

    // Voice pack.
    let voice_cls = format!("{pkg}Voice");
    let voice_name = spec.voice_name.replace('"', "'").replace(['\r', '\n'], " ");
    let voice_base = spec.voice_base.as_deref().unwrap_or("XGame.xVoicePack");
    let mut uc = format!(
        "// Generated by Unrealizer port-ut2004 from a voice spec.\nclass {voice_cls} extends {voice_base};\n\n{loads}defaultproperties\n{{\n"
    );
    let _ = writeln!(uc, "    VoicePackName=\"{voice_name}\"");
    let gender = match spec.gender.as_deref() {
        Some(g) if g.eq_ignore_ascii_case("female") => "VG_Female",
        Some(g) if g.eq_ignore_ascii_case("male") => "VG_Male",
        _ if female => "VG_Female",
        _ => "VG_Male",
    };
    let _ = writeln!(uc, "    VoiceGender={gender}");
    for l in &spec.voice {
        let _ = writeln!(uc, "    {}", sub(l.trim()));
    }
    uc.push_str("}\n");
    files.insert(
        PathBuf::from(format!("{pkg}/Classes/{voice_cls}.uc")),
        uc.into_bytes(),
    );
    let registration = format!(
        "[Public]\nObject=(Name={pkg}.{voice_cls},Class=Class,MetaClass=XGame.xVoicePack,Description=\"{voice_name}\")\n"
    );
    files.insert(
        PathBuf::from(format!("System/{pkg}.int")),
        registration.into_bytes(),
    );

    // Sound group: stock group of the species underneath, ours on top.
    let group_cls = format!("{pkg}SoundGroup");
    let base_group = stock_sound_group(species, female);
    let pick = |names: &[String]| -> Option<String> {
        // A spec sound, or a literal `Sound'Pkg.Name'` (stock sounds stay where they are).
        let r: Vec<String> = names
            .iter()
            .filter_map(|n| {
                refs.get(n)
                    .cloned()
                    .or_else(|| n.starts_with("Sound'").then(|| n.clone()))
            })
            .collect();
        if r.is_empty() {
            return None;
        }
        let mut s = format!("            switch (Rand({}))\n            {{\n", r.len());
        for (i, x) in r.iter().enumerate() {
            let _ = writeln!(s, "                case {i}: return {x};");
        }
        s.push_str("            }\n");
        Some(s)
    };
    let mut g = format!(
        "// Generated by Unrealizer port-ut2004 from a voice spec.\nclass {group_cls} extends {base_group};\n\n{loads}static function Sound GetSound(ESoundType SoundType)\n{{\n    switch (SoundType)\n    {{\n"
    );
    let mut covered = Vec::new();
    for e in EFFORTS {
        if let Some(body) = spec.efforts.get(e).and_then(|n| pick(n)) {
            let _ = writeln!(g, "        case EST_{e}:\n{body}            break;");
            covered.push(e);
        }
    }
    g.push_str("    }\n    return Super.GetSound(SoundType);\n}\n");
    for (key, func) in [("Pain", "GetHitSound"), ("Death", "GetDeathSound")] {
        if let Some(body) = spec.efforts.get(key).and_then(|n| pick(n)) {
            let body = body.replace("            ", "    ");
            let _ = write!(
                g,
                "\nstatic function Sound {func}()\n{{\n{body}    return Super.{func}();\n}}\n"
            );
            covered.push(key);
        }
    }
    files.insert(
        PathBuf::from(format!("{pkg}/Classes/{group_cls}.uc")),
        g.into_bytes(),
    );
    notes.push(format!(
        "own effort sounds: {} (the rest stay {base_group})",
        if covered.is_empty() {
            "none".to_string()
        } else {
            covered.join(", ")
        }
    ));

    // Species: the stock one, with our voice and sound group (and the
    // character's effect code, when the spec has it).
    let species_cls = format!("{pkg}Species");
    let mesh = format!("{pkg}.{pkg}Mesh");
    let (mut fx_vars, mut fx_locals) = (String::new(), String::new());
    let (mut fx_head, mut fx_setup, mut fx_defaults) =
        (String::new(), String::new(), String::new());
    if let Some(fx) = &spec.fx {
        for p in &fx.packages {
            let _ = writeln!(fx_head, "#exec OBJ LOAD FILE={}.u", p.name);
        }
        let copied: BTreeMap<String, String> = fx
            .copy
            .iter()
            .filter_map(|c| c.file.file_stem().and_then(|x| x.to_str()))
            .map(|n| (n.to_ascii_lowercase(), format!("{pkg}_{n}")))
            .collect();
        let apply = |t: String| -> String {
            fx.replace.iter().fold(t, |acc, (a, b)| {
                acc.replace(a, &b.replace("%MESH%", &mesh).replace("%PKG%", pkg))
            })
        };
        for c in &fx.copy {
            let src = std::fs::read_to_string(&c.file)
                .map_err(|e| bad(format!("{}: {e}", c.file.display())))?;
            let name = c.file.file_stem().and_then(|x| x.to_str()).unwrap_or("Fx");
            let body = apply(fx_copy_class(&src, &c.package, &copied));
            let mut head = String::new();
            for p in &fx.packages {
                let _ = writeln!(head, "#exec OBJ LOAD FILE={}.u", p.name);
            }
            files.insert(
                PathBuf::from(format!("{pkg}/Classes/{pkg}_{name}.uc")),
                format!(
                    "// Generated by Unrealizer port-ut2004 from {} ({}), for {mesh}.\n{head}{body}",
                    c.file.display(),
                    c.package
                )
                .into_bytes(),
            );
        }
        let rw = |t: &str| apply(fx_rewrite(t, &copied));
        for l in &fx.locals {
            let _ = writeln!(fx_locals, "    {}", rw(l.trim()));
        }
        for l in &fx.setup {
            let _ = writeln!(fx_setup, "    {}", rw(l.trim_end()));
        }
        let steps: Vec<String> = fx
            .footsteps
            .iter()
            .filter_map(|n| {
                refs.get(n)
                    .cloned()
                    .or_else(|| n.starts_with("Sound'").then(|| n.clone()))
            })
            .collect();
        let mut loaded = HashSet::new();
        for step in &steps {
            if let Some((package, _)) = step.strip_prefix("Sound'").and_then(|s| s.split_once('.'))
            {
                if !package.eq_ignore_ascii_case(pkg) && loaded.insert(package.to_ascii_lowercase())
                {
                    let _ = writeln!(fx_head, "#exec OBJ LOAD FILE={package}.uax");
                }
            }
        }
        if !steps.is_empty() {
            fx_vars.push_str("var Sound Footsteps;\n");
            fx_setup.push_str(
                "    for (i = 0; i < 11; i++)\n        P.SoundFootsteps[i] = default.Footsteps;\n",
            );
            fx_locals.push_str("    local int i;\n");
            fx_defaults.push_str("    Begin Object Class=SoundGroup Name=PortFootsteps\n");
            for (i, r) in steps.iter().enumerate() {
                let _ = writeln!(fx_defaults, "        Sounds({i})={r}");
            }
            fx_defaults.push_str("    End Object\n    Footsteps=SoundGroup'PortFootsteps'\n");
        }
        for l in &fx.species_defaults {
            let _ = writeln!(fx_defaults, "    {}", rw(l.trim()));
        }
        notes.push(format!(
            "character effects: {} setup statement(s) from {}; {} class(es) copied for this mesh",
            fx.setup.len(),
            fx.packages
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            fx.copy.len()
        ));
    }
    let setup_fn = species_setup(pkg, &fx_locals, &fx_setup);
    let sp = format!(
        "// Generated by Unrealizer port-ut2004: {species} with this port's voice.\nclass {species_cls} extends {species} abstract;\n\n{fx_head}{fx_vars}\n{setup_fn}\ndefaultproperties\n{{\n    MaleVoice=\"{pkg}.{voice_cls}\"\n    FemaleVoice=\"{pkg}.{voice_cls}\"\n    MaleSoundGroup=\"{pkg}.{group_cls}\"\n    FemaleSoundGroup=\"{pkg}.{group_cls}\"\n{fx_defaults}}}\n"
    );
    files.insert(
        PathBuf::from(format!("{pkg}/Classes/{species_cls}.uc")),
        sp.into_bytes(),
    );
    Ok(VoiceBuild {
        files,
        species: format!("{pkg}.{species_cls}"),
        voice_class: format!("{pkg}.{voice_cls}"),
        imports,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, amp: f32, secs: f32) -> Pcm {
        let n = (rate as f32 * secs) as usize;
        Pcm {
            rate,
            channels: 1,
            samples: (0..n).map(|i| amp * (i as f32 * 0.07).sin()).collect(),
        }
    }

    #[test]
    fn levels_to_target_and_respects_ceiling() {
        let mut p = tone(22050, 0.05, 1.0);
        level_to(&mut p, -12.0);
        assert!(
            (active_rms_db(&p) - -12.0).abs() < 0.3,
            "{}",
            active_rms_db(&p)
        );
        assert!(p.samples.iter().all(|s| s.abs() <= CEILING + 1e-4));
    }

    #[test]
    fn wav_round_trip_16bit() {
        let p = tone(11025, 0.5, 0.2);
        let q = parse_wav(&write_wav16(&p)).unwrap();
        assert_eq!(q.rate, 11025);
        assert_eq!(q.samples.len(), p.samples.len());
        assert!((q.samples[100] - p.samples[100]).abs() < 1e-4);
    }

    #[test]
    fn mixed_case_imports_keep_the_source_group() {
        for fields in [
            "NAME=Flare GROUP=FX",
            "Name=Flare Group=FX",
            "name=Flare group=FX",
        ] {
            let src = format!("#exec TEXTURE IMPORT {fields} FILE=Flare.tga\nTexture'Flare'");
            assert_eq!(
                fx_copy_class(&src, "SourcePkg", &BTreeMap::new()),
                "Texture'SourcePkg.FX.Flare'\n"
            );
        }
    }

    #[test]
    fn unicode_literals_survive_fx_renames() {
        let copied = BTreeMap::from([("flare".into(), "Hero_Flare".into())]);
        assert_eq!(
            fx_rewrite("Flare Label=\"José 雪 Flare\"", &copied),
            "Hero_Flare Label=\"José 雪 Flare\""
        );
    }

    #[test]
    fn wav_rejects_truncated_frames_but_accepts_pipe_length() {
        let mut wav = write_wav16(&Pcm {
            rate: 8000,
            channels: 2,
            samples: vec![0.; 8],
        });
        assert!(parse_wav(&wav).is_some());
        for cut in [1, 8] {
            assert!(parse_wav(&wav[..wav.len() - cut]).is_none());
        }
        // A broken tag after the sound does not lose any of it.
        let mut tagged = wav.clone();
        tagged.extend_from_slice(b"LIST\x40\0\0\0INFO");
        assert_eq!(parse_wav(&tagged).unwrap().samples.len(), 8);
        wav[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_wav(&wav).is_some());
        assert!(parse_wav(&wav[..wav.len() - 2]).is_none());
    }

    #[test]
    fn literal_footsteps_load_their_sound_package() {
        let spec = serde_json::from_str(
            r#"{"voice_name":"Demo","sounds":{},"fx":{"footsteps":["Sound'ExtraSteps.Stone'"]}}"#,
        )
        .unwrap();
        let b = build_voice(&spec, "Hero", "Species", false, None).unwrap();
        let sp = String::from_utf8_lossy(&b.files[Path::new("Hero/Classes/HeroSpecies.uc")]);
        assert!(
            sp.find("#exec OBJ LOAD FILE=ExtraSteps.uax").unwrap()
                < sp.find("Sound'ExtraSteps.Stone'").unwrap()
        );
    }

    #[test]
    fn colliding_sound_names_keep_distinct_wavs_and_references() {
        let dir = super::super::test_dir("voice");
        let file = dir.join("voice.wav");
        std::fs::write(
            &file,
            write_wav16(&Pcm {
                rate: 8000,
                channels: 1,
                samples: vec![0.; 4],
            }),
        )
        .unwrap();
        let mut spec: VoiceSpec =
            serde_json::from_str(r#"{"voice_name":"Demo","sounds":{}}"#).unwrap();
        for name in ["A-B", "a.b", "a_b_2"] {
            spec.sounds.insert(
                name.into(),
                VoiceSound {
                    wav: Some(file.clone()),
                    package: None,
                    object: None,
                    role: "voice".into(),
                },
            );
            spec.voice.push(format!("Line=@{name}"));
        }
        let b = build_voice(&spec, "Hero", "Species", false, None).unwrap();
        let text = String::from_utf8_lossy(&b.files[Path::new("Hero/Classes/HeroVoice.uc")]);
        for obj in ["A_B", "a_b_3", "a_b_2"] {
            assert!(b
                .files
                .contains_key(&PathBuf::from(format!("Hero/Sounds/{obj}.wav"))));
            assert!(text.contains(&format!("Sound'Hero.Voice.{obj}'")));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn builds_classes_with_sound_refs() {
        let dir = std::env::temp_dir().join(format!("uvoice_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("a.wav");
        std::fs::write(&wav, write_wav16(&tone(22050, 0.3, 0.3))).unwrap();
        let mut sounds = BTreeMap::new();
        for n in ["M1gotit", "M1death"] {
            sounds.insert(
                n.to_string(),
                VoiceSound {
                    wav: Some(wav.clone()),
                    package: None,
                    object: None,
                    role: if n.ends_with("death") {
                        "death"
                    } else {
                        "voice"
                    }
                    .into(),
                },
            );
        }
        let spec = VoiceSpec {
            voice_name: "Test".into(),
            gender: Some("male".into()),
            sounds,
            voice: vec!["AckSound(0)=@M1gotit".into(), "numAcks=1".into()],
            voice_base: None,
            fx: None,
            efforts: [
                ("Death".to_string(), vec!["M1death".to_string()]),
                (
                    "Gasp".to_string(),
                    vec!["Sound'PlayerSounds.Final.GaspAlienMale'".to_string()],
                ),
            ]
            .into(),
        };
        let b = build_voice(&spec, "PortX", "xGame.SPECIES_Merc", false, None).unwrap();
        let v = String::from_utf8(b.files[&PathBuf::from("PortX/Classes/PortXVoice.uc")].clone())
            .unwrap();
        assert!(v.contains("AckSound(0)=Sound'PortX.Voice.M1gotit'"));
        assert_eq!(
            b.files[&PathBuf::from("System/PortX.int")],
            b"[Public]\nObject=(Name=PortX.PortXVoice,Class=Class,MetaClass=XGame.xVoicePack,Description=\"Test\")\n"
        );
        assert!(b.imports.contains(
            "#exec AUDIO IMPORT FILE=Sounds\\M1gotit.wav NAME=M1gotit PACKAGE=PortX GROUP=Voice"
        ));
        let g =
            String::from_utf8(b.files[&PathBuf::from("PortX/Classes/PortXSoundGroup.uc")].clone())
                .unwrap();
        assert!(g.contains("extends XGame.xMercMaleSoundGroup"));
        assert!(g.contains("GetDeathSound"));
        assert!(g.contains("#exec OBJ LOAD FILE=PlayerSounds.uax"));
        assert!(g.contains("case 0: return Sound'PlayerSounds.Final.GaspAlienMale';"));
        assert_eq!(b.species, "PortX.PortXSpecies");
        // Even with no effect code: a skeletizing death keeps the port's own
        // body (the stock skeleton mesh lacks its ragdoll's bones).
        let sp =
            String::from_utf8(b.files[&PathBuf::from("PortX/Classes/PortXSpecies.uc")].clone())
                .unwrap();
        assert!(sp.contains("if (!Super.Setup(P, rec))"));
        assert!(sp.contains("if (P.RagdollOverride ~= \"PortX\")\n        P.SkeletonMesh = None;"));

        // Floor-independent footsteps: one random group on every surface.
        let mut spec = spec;
        spec.fx = Some(
            serde_json::from_str(
                r#"{"packages":[{"name":"FxPkg"}],"footsteps":["M1gotit","Sound'A.B'"],"ragdoll":"Rag1"}"#,
            )
            .unwrap(),
        );
        let b = build_voice(&spec, "PortX", "xGame.SPECIES_Merc", false, None).unwrap();
        let sp =
            String::from_utf8(b.files[&PathBuf::from("PortX/Classes/PortXSpecies.uc")].clone())
                .unwrap();
        assert!(sp.contains("#exec OBJ LOAD FILE=FxPkg.u"));
        assert!(sp.contains("P.SoundFootsteps[i] = default.Footsteps;"));
        assert!(sp.contains("Sounds(0)=Sound'PortX.Voice.M1gotit'"));
        assert!(sp.contains("Sounds(1)=Sound'A.B'"));
        assert!(sp.contains("Footsteps=SoundGroup'PortFootsteps'"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
