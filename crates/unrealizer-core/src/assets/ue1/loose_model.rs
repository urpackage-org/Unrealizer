// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Loose UE1 model files: a `.3d` pair plus the import script (`.mac`) and
//! PCX skins that sat next to it in Epic's 1995-98 model folders.
//!
//! Accepted inputs:
//! - `X_d.3d` / `X_a.3d` (and `Xd.3d`, `*_d.3d_nested/` siblings), as before;
//! - 1995-96 dev names `DATAnn.3D` / `ANIVnn.3D` (also `DATA_WOM` / `ANIV_WOM`);
//! - an import script (`.mac`, or a `.uc` with `#exec` lines) holding
//!   `MESH IMPORT ... ANIVFILE=... DATAFILE=...`.
//!
//! The script supplies what the `.3d` files lack: `MESH SEQUENCE` names,
//! `MESH ORIGIN` placement, `MESHMAP SCALE` and the skins (`TEXTURE IMPORT`
//! plus `MESHMAP SETTEXTURE NUM=`). When a `.3d` is opened directly, a script in
//! the same folder that imports it is picked up automatically.
//!
//! Skins are 8-bit PCX files; `PALETTE=Other` borrows another skin's palette
//! and `FLAGS=2` makes palette index 0 transparent (masked).

use std::path::{Path, PathBuf};

use crate::error::{ParseError, Result};
use crate::ir::material::PF_MASKED;
use crate::ir::math::{rotate_by_axes, rotator_axes};
use crate::ir::{IrMorphSequence, IrSkeletalMesh, IrTexture, IrTextureMip};

/// A loose model with its per-material-slot skins.
#[derive(Debug, Clone)]
pub struct LooseModel {
    pub mesh: IrSkeletalMesh,
    /// One entry per `mesh.materials` slot.
    pub slot_textures: Vec<Option<IrTexture>>,
    pub data_path: PathBuf,
    pub anim_path: Option<PathBuf>,
    /// The import script the names, sequences and skins came from.
    pub script: Option<PathBuf>,
}

/// One mesh imported by a script.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScriptMesh {
    pub name: String,
    pub data_file: String,
    pub anim_file: String,
    pub origin: [f32; 3],
    /// Pitch, yaw, roll in 65536-per-turn units.
    pub rotation: [i32; 3],
    pub scale: Option<[f32; 3]>,
    pub sequences: Vec<IrMorphSequence>,
    /// `(NUM, texture name)` from `MESHMAP SETTEXTURE`.
    pub skins: Vec<(u32, String)>,
}

/// One `TEXTURE IMPORT` line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScriptTexture {
    pub name: String,
    pub file: String,
    pub palette: Option<String>,
    pub masked: bool,
}

/// What an import script declares.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ImportScript {
    pub meshes: Vec<ScriptMesh>,
    pub textures: Vec<ScriptTexture>,
    /// Other scripts this one runs (`MACRO PLAY FILE=`).
    pub plays: Vec<String>,
}

/// Split one script line into its command words and `KEY=VALUE` pairs.
fn tokens(line: &str) -> (Vec<String>, Vec<(String, String)>) {
    let mut words = Vec::new();
    let mut pairs = Vec::new();
    let mut rest = line.trim();
    while !rest.is_empty() {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let tok = &rest[..end];
        if let Some((k, v)) = tok.split_once('=') {
            let (value, consumed) = if let Some(q) = v.strip_prefix('"') {
                // Quoted value: may contain spaces.
                let start = rest.find('"').unwrap_or(0) + 1;
                match rest[start..].find('"') {
                    Some(close) => (rest[start..start + close].to_string(), start + close + 1),
                    None => (q.to_string(), end),
                }
            } else {
                (v.to_string(), end)
            };
            pairs.push((k.to_ascii_uppercase(), value));
            rest = rest[consumed.min(rest.len())..].trim_start();
        } else {
            words.push(tok.to_ascii_uppercase());
            rest = rest[end..].trim_start();
        }
    }
    (words, pairs)
}

fn get<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn num(pairs: &[(String, String)], key: &str) -> Option<f32> {
    get(pairs, key)?.parse().ok()
}

/// Parse a `.mac` import script (or the `#exec` lines of a `.uc`).
pub fn parse_import_script(text: &str) -> ImportScript {
    let mut script = ImportScript::default();
    // MESHMAP name -> mesh name (`MESHMAP NEW MESHMAP=PWoman MESH=Woman`).
    let mut meshmaps: Vec<(String, String)> = Vec::new();
    for raw in text.lines() {
        let line = raw.split(';').next().unwrap_or("").trim();
        let line = line
            .strip_prefix("#exec")
            .or_else(|| line.strip_prefix("#EXEC"))
            .unwrap_or(line)
            .trim();
        if line.is_empty() {
            continue;
        }
        let (words, pairs) = tokens(line);
        let cmd = (
            words.first().map(String::as_str).unwrap_or(""),
            words.get(1).map(String::as_str).unwrap_or(""),
        );
        let mesh_of = |script: &mut ImportScript, name: &str| -> Option<usize> {
            script
                .meshes
                .iter()
                .position(|m| m.name.eq_ignore_ascii_case(name))
        };
        match cmd {
            ("MESH", "IMPORT") => {
                if let (Some(name), Some(data)) = (get(&pairs, "MESH"), get(&pairs, "DATAFILE")) {
                    script.meshes.push(ScriptMesh {
                        name: name.to_string(),
                        data_file: data.to_string(),
                        anim_file: get(&pairs, "ANIVFILE").unwrap_or("").to_string(),
                        ..Default::default()
                    });
                }
            }
            // A rigged ActorX mesh (`MESH MODELIMPORT MESH=Body MODELFILE=models\Body.PSK`).
            ("MESH", "MODELIMPORT") => {
                if let (Some(name), Some(data)) = (get(&pairs, "MESH"), get(&pairs, "MODELFILE")) {
                    script.meshes.push(ScriptMesh {
                        name: name.to_string(),
                        data_file: data.to_string(),
                        ..Default::default()
                    });
                }
            }
            ("MESH", "ORIGIN") => {
                if let Some(i) = get(&pairs, "MESH").and_then(|n| mesh_of(&mut script, n)) {
                    let m = &mut script.meshes[i];
                    m.origin = [
                        num(&pairs, "X").unwrap_or(0.0),
                        num(&pairs, "Y").unwrap_or(0.0),
                        num(&pairs, "Z").unwrap_or(0.0),
                    ];
                    // Script rotations count 256 per turn.
                    let rot = |k| (num(&pairs, k).unwrap_or(0.0) * 256.0) as i32;
                    m.rotation = [rot("PITCH"), rot("YAW"), rot("ROLL")];
                }
            }
            ("MESH", "SEQUENCE") => {
                if let Some(i) = get(&pairs, "MESH").and_then(|n| mesh_of(&mut script, n)) {
                    if let (Some(seq), Some(start), Some(count)) = (
                        get(&pairs, "SEQ"),
                        num(&pairs, "STARTFRAME"),
                        num(&pairs, "NUMFRAMES"),
                    ) {
                        script.meshes[i].sequences.push(IrMorphSequence {
                            name: seq.to_string(),
                            start_frame: start.max(0.0) as u32,
                            num_frames: count.max(0.0) as u32,
                            rate: num(&pairs, "RATE").unwrap_or(30.0),
                        });
                    }
                }
            }
            ("MESHMAP", "NEW") => {
                if let (Some(map), Some(mesh)) = (get(&pairs, "MESHMAP"), get(&pairs, "MESH")) {
                    meshmaps.push((map.to_string(), mesh.to_string()));
                }
            }
            ("MESHMAP", "SCALE") | ("MESHMAP", "SETTEXTURE") => {
                let Some(map) = get(&pairs, "MESHMAP") else {
                    continue;
                };
                let mesh = meshmaps
                    .iter()
                    .find(|(m, _)| m.eq_ignore_ascii_case(map))
                    .map(|(_, mesh)| mesh.clone())
                    .unwrap_or_else(|| map.to_string());
                let Some(i) = mesh_of(&mut script, &mesh) else {
                    continue;
                };
                if cmd.1 == "SCALE" {
                    script.meshes[i].scale = Some([
                        num(&pairs, "X").unwrap_or(1.0),
                        num(&pairs, "Y").unwrap_or(1.0),
                        num(&pairs, "Z").unwrap_or(1.0),
                    ]);
                } else if let (Some(n), Some(tex)) = (num(&pairs, "NUM"), get(&pairs, "TEXTURE")) {
                    script.meshes[i]
                        .skins
                        .push((n.max(0.0) as u32, tex.to_string()));
                }
            }
            ("MACRO", "PLAY") => {
                if let Some(file) = get(&pairs, "FILE") {
                    script.plays.push(file.to_string());
                }
            }
            ("TEXTURE", "IMPORT") => {
                if let (Some(name), Some(file)) = (get(&pairs, "NAME"), get(&pairs, "FILE")) {
                    let flags = get(&pairs, "FLAGS")
                        .and_then(|f| f.parse::<u32>().ok())
                        .unwrap_or(0);
                    script.textures.push(ScriptTexture {
                        name: name.to_string(),
                        file: file.to_string(),
                        palette: get(&pairs, "PALETTE").map(str::to_string),
                        masked: flags & 2 != 0 || get(&pairs, "MASKED").is_some_and(|v| v == "1"),
                    });
                }
            }
            _ => {}
        }
    }
    script
}

/// Skins a class script assigns in code: `Skins[N] = Texture'Name';` as
/// `(N, Name)`, the first assignment to each `N` only (a class that picks
/// one of several at random shows the first here).
pub fn script_code_skins(text: &str) -> Vec<(u32, String)> {
    let mut out: Vec<(u32, String)> = Vec::new();
    for raw in text.lines() {
        let line: String = raw
            .split("//")
            .next()
            .unwrap_or("")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let lower = line.to_ascii_lowercase();
        let Some(rest) = lower.strip_prefix("skins[") else {
            continue;
        };
        let Some((index, value)) = rest.split_once("]=texture'") else {
            continue;
        };
        let (Ok(index), Some(len)) = (index.parse::<u32>(), value.find('\'')) else {
            continue;
        };
        if len > 0 && !out.iter().any(|(n, _)| *n == index) {
            // Same offsets in `line`: lowercasing ASCII keeps byte positions.
            let start = line.len() - value.len();
            let name = &line[start..start + len];
            let name = name.rsplit('.').next().unwrap_or(name);
            out.push((index, name.to_string()));
        }
    }
    out
}

/// Last component of a DOS/Unix path written in a script.
fn base_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Case-insensitive lookup of `name` in `dir`.
pub(in crate::assets) fn find_ci(dir: &Path, name: &str) -> Option<PathBuf> {
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let p = e.path();
        (p.is_file()
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(name)))
        .then_some(p)
    })
}

/// Find a file a script names: its folder, the parent, then a `models` or
/// `textures` folder.
fn resolve_script_file(script_dir: &Path, written: &str) -> Option<PathBuf> {
    let name = base_name(written);
    let mut dirs = vec![script_dir.to_path_buf()];
    if let Some(parent) = script_dir.parent() {
        dirs.push(parent.to_path_buf());
    }
    for d in dirs.clone() {
        for sub in ["models", "textures"] {
            if let Some(found) = std::fs::read_dir(&d).ok().and_then(|it| {
                it.flatten().map(|e| e.path()).find(|p| {
                    p.is_dir() && p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(sub))
                })
            }) {
                dirs.push(found);
            }
        }
    }
    dirs.iter().find_map(|d| find_ci(d, name))
}

/// Skins for a loose rigged `.psk`, one per `mesh.materials` slot, from the
/// class script that imports it: a `.uc` in the folder beside the model's
/// (`Classes`, next to `Models`) whose `MESH MODELIMPORT` names this file,
/// with its `MESHMAP SETTEXTURE` and `TEXTURE IMPORT` lines. Empty slots when
/// no script names the file, so nothing is ever paired by guesswork.
pub fn psk_script_skins(psk_path: &Path, mesh: &IrSkeletalMesh) -> Vec<Option<IrTexture>> {
    let mut out = vec![None; mesh.materials.len()];
    let Some(data_name) = psk_path.file_name().and_then(|n| n.to_str()) else {
        return out;
    };
    let dir = psk_path.parent().unwrap_or(Path::new(""));
    let Some(root) = dir.parent() else {
        return out;
    };
    let Ok(folders) = std::fs::read_dir(if root.as_os_str().is_empty() {
        Path::new(".")
    } else {
        root
    }) else {
        return out;
    };
    let mut scripts: Vec<PathBuf> = folders
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flat_map(|it| it.flatten().map(|e| e.path()))
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("uc"))
                && p.metadata().is_ok_and(|m| m.len() < 256 * 1024)
        })
        .collect();
    scripts.sort();
    for path in scripts {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let script = parse_import_script(&String::from_utf8_lossy(&bytes));
        let Some(sm) = script
            .meshes
            .iter()
            .find(|m| base_name(&m.data_file).eq_ignore_ascii_case(data_name))
        else {
            continue;
        };
        let script_dir = path.parent().unwrap_or(Path::new(""));
        for (slot, material) in out.iter_mut().zip(&mesh.materials) {
            // A later SETTEXTURE for the same slot replaces an earlier one.
            if let Some((_, name)) = sm
                .skins
                .iter()
                .rev()
                .find(|(n, _)| i64::from(*n) == i64::from(material.skin_index))
            {
                *slot = load_skin(script_dir, &script, name, false);
            }
        }
        break;
    }
    out
}

// Names such as DataBot_d and AnivBot_a also look like legacy prefixes.
fn suffix_pair(path: &Path, stem: &str) -> Option<(PathBuf, PathBuf)> {
    let (base, suffix) = stem.rsplit_once('_')?;
    let dir = path.parent()?;
    if suffix.eq_ignore_ascii_case("d") {
        Some((path.to_owned(), find_ci(dir, &format!("{base}_a.3d"))?))
    } else if suffix.eq_ignore_ascii_case("a") {
        Some((find_ci(dir, &format!("{base}_d.3d"))?, path.to_owned()))
    } else {
        None
    }
}

/// The other half of a `.3d` pair: `(data, anim)` for any of the accepted
/// names, or `None` when `path` is not a recognised `.3d` name.
pub fn pair_paths(path: &Path) -> Option<(PathBuf, Option<PathBuf>)> {
    let stem = path.file_stem()?.to_str()?;
    let upper = stem.to_ascii_uppercase();
    let dir = path.parent().unwrap_or(Path::new(""));
    let sibling = |s: String| find_ci(dir, &format!("{s}.3d"));
    if upper.starts_with("DATA") || upper.starts_with("ANIV") {
        if let Some((data, anim)) = suffix_pair(path, stem) {
            return Some((data, Some(anim)));
        }
    }
    // 1995-96 dev names: DATAnn / ANIVnn.
    if let Some(rest) = upper.strip_prefix("DATA") {
        return Some((
            path.to_path_buf(),
            sibling(format!("ANIV{}", &stem[4..])).filter(|_| !rest.is_empty()),
        ));
    }
    if upper.starts_with("ANIV") {
        let data = sibling(format!("DATA{}", &stem[4..]))?;
        return Some((data, Some(path.to_path_buf())));
    }
    if upper.ends_with("_A") || (upper.ends_with('A') && !upper.ends_with("_D")) {
        let base = &stem[..stem.len() - 1];
        let data = sibling(format!("{base}d")).or_else(|| sibling(format!("{base}D")))?;
        return Some((data, Some(path.to_path_buf())));
    }
    if upper.ends_with('D') {
        return Some((path.to_path_buf(), animation_path(path)));
    }
    None
}

/// The `*_a.3d` / `*a.3d` animation file for a `*_d.3d` / `*d.3d` data path,
/// handling mixed casing and `*_d.3d_nested/` sibling directories.
pub fn animation_path(data_path: &Path) -> Option<PathBuf> {
    let stem = data_path.file_stem()?.to_str()?;
    let upper = stem.to_ascii_uppercase();
    if let Some(rest) = upper.strip_prefix("DATA") {
        if let Some((_, anim)) = suffix_pair(data_path, stem) {
            return Some(anim);
        }
        if !rest.is_empty() {
            return find_ci(
                data_path.parent().unwrap_or(Path::new("")),
                &format!("ANIV{}.3d", &stem[4..]),
            );
        }
    }
    let mut candidate_stems = Vec::new();
    let mut has_underscore_d = None;
    if stem.len() > 2 && stem.as_bytes()[stem.len() - 2..].eq_ignore_ascii_case(b"_d") {
        let base = &stem[..stem.len() - 2];
        has_underscore_d = Some(base);
        candidate_stems.push(format!("{base}_a"));
    } else if stem.len() > 1 && stem.as_bytes()[stem.len() - 1].eq_ignore_ascii_case(&b'd') {
        let base = &stem[..stem.len() - 1];
        candidate_stems.push(format!("{base}a"));
    } else {
        return None;
    }

    if let Some(dir) = data_path.parent() {
        let search_dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        for cand in &candidate_stems {
            if let Some(found) = find_ci(search_dir, &format!("{cand}.3d")) {
                return Some(found);
            }
        }
        // `<stem>_d.3d_nested/` -> sibling `<stem>_a.3d_nested/`
        if let (Some(dir_name), Some(grandparent)) = (
            search_dir.file_name().and_then(|n| n.to_str()),
            search_dir.parent(),
        ) {
            if dir_name.to_ascii_lowercase().ends_with("_d.3d_nested") {
                let prefix_len = dir_name.len() - "_d.3d_nested".len();
                let target_dir = format!("{}_a.3d_nested", &dir_name[..prefix_len]);
                if let Ok(entries) = std::fs::read_dir(grandparent) {
                    for ep in entries.flatten().map(|e| e.path()) {
                        if ep.is_dir()
                            && ep
                                .file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|n| n.eq_ignore_ascii_case(&target_dir))
                        {
                            for cand in &candidate_stems {
                                if let Some(found) = find_ci(&ep, &format!("{cand}.3d")) {
                                    return Some(found);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    has_underscore_d.map(|base| data_path.with_file_name(format!("{base}_a.3d")))
}

/// Whether `path` is an import script (`.mac`), a `.3d` this module opens, or
/// a 1995 "Unreal Resource" file.
pub fn is_loose_model_path(path: &Path) -> bool {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("mac") => true,
        Some("3d") => pair_paths(path).is_some(),
        _ => super::unreal_resource::is_unreal_resource_path(path),
    }
}

/// Whether `path` is script text the import lines can be read from: a
/// `.mac`, or (`classes`) a class script. Source trees keep class scripts as
/// `.uc` files or as `.u` text bundles, which share the extension of a
/// compiled package.
fn is_script_text(path: &Path, classes: bool) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let (wanted, limit) = match ext.as_deref() {
        Some("mac") => (true, 256 * 1024),
        Some("uc" | "u") => (classes, 4 * 1024 * 1024),
        _ => (false, 0),
    };
    wanted
        && path.metadata().is_ok_and(|m| m.len() < limit)
        && (ext.as_deref() != Some("u") || {
            use std::io::Read;
            let mut head = [0u8; 256];
            let n = std::fs::File::open(path)
                .and_then(|mut f| f.read(&mut head))
                .unwrap_or(0);
            n > 0 && !head[..n].contains(&0)
        })
}

/// Scripts that import `data_path`: `.mac` files in its folder and the
/// parent, then the class scripts of a `Classes` folder beside it (a source
/// tree's `Classes` + `Models`, whose `#exec` lines name `..\MODELS\X.3D`).
fn find_script_for(
    data_path: &Path,
    anim_path: Option<&Path>,
) -> Option<(PathBuf, ImportScript, usize)> {
    let data_name = data_path.file_name()?.to_str()?;
    // Scripts can import one data file with several animations: take the one
    // that names the animation beside it, else the first.
    let anim_name = anim_path.and_then(|p| p.file_name()?.to_str());
    let mut first = None;
    let dir = data_path.parent().unwrap_or(Path::new(""));
    let mut dirs = vec![(dir.to_path_buf(), false)];
    if let Some(p) = dir.parent() {
        dirs.push((p.to_path_buf(), false));
        let p = if p.as_os_str().is_empty() {
            Path::new(".")
        } else {
            p
        };
        if let Some(classes) = std::fs::read_dir(p).ok().and_then(|it| {
            it.flatten().map(|e| e.path()).find(|c| {
                c.is_dir()
                    && c.file_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case("classes"))
            })
        }) {
            dirs.push((classes, true));
        }
    }
    for (d, classes) in dirs {
        let d = if d.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            d
        };
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        let mut macs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| is_script_text(p, classes))
            .collect();
        macs.sort();
        for mac in macs {
            let Ok(bytes) = std::fs::read(&mac) else {
                continue;
            };
            let script = parse_import_script(&String::from_utf8_lossy(&bytes));
            let imports = |m: &ScriptMesh| base_name(&m.data_file).eq_ignore_ascii_case(data_name);
            let paired = script.meshes.iter().position(|m| {
                imports(m)
                    && anim_name.is_some_and(|a| base_name(&m.anim_file).eq_ignore_ascii_case(a))
            });
            if let Some(i) = paired {
                return Some((mac, script, i));
            }
            if first.is_none() {
                if let Some(i) = script.meshes.iter().position(imports) {
                    first = Some((mac, script, i));
                }
            }
        }
    }
    first
}

/// Decode an 8-bit (paletted) or 24-bit PCX image to RGBA8. `palette`
/// overrides the file's own palette; `masked` makes index 0 transparent.
/// Returns `(width, height, rgba)`.
pub fn decode_pcx(
    bytes: &[u8],
    palette: Option<&[u8; 768]>,
    masked: bool,
) -> Result<(u32, u32, Vec<u8>)> {
    let bad = |m: &str| ParseError::InvalidData {
        offset: 0,
        message: format!("PCX: {m}"),
    };
    if bytes.len() < 128 || bytes[0] != 0x0A {
        return Err(bad("not a PCX file"));
    }
    let le16 = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]) as u32;
    let (encoding, bpp) = (bytes[2], bytes[3]);
    let (x0, y0, x1, y1) = (le16(4), le16(6), le16(8), le16(10));
    let planes = bytes[65] as u32;
    let bpl = le16(66);
    if x1 < x0 || y1 < y0 || bpp != 8 || !(planes == 1 || planes == 3) {
        return Err(bad("only 8-bit paletted or 24-bit images are supported"));
    }
    let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);
    if w > 8192 || h > 8192 || bpl < w {
        return Err(bad("bad dimensions"));
    }
    let line = (bpl * planes) as usize;
    let need = line * h as usize;
    // A skin borrowing its palette can have pixel data at the marker offset.
    let stored_palette = if planes == 1 && palette.is_none() {
        pcx_palette(bytes)
    } else {
        None
    };
    let pixels = if stored_palette.is_some() {
        &bytes[..bytes.len() - 769]
    } else {
        bytes
    };
    let mut raw = Vec::with_capacity(need.min(pixels.len()));
    let mut i = 128;
    while raw.len() < need && i < pixels.len() {
        let b = pixels[i];
        i += 1;
        if encoding == 1 && b & 0xC0 == 0xC0 {
            let count = (b & 0x3F) as usize;
            let v = *pixels.get(i).ok_or_else(|| bad("truncated run"))?;
            i += 1;
            raw.extend(std::iter::repeat_n(v, count));
        } else {
            raw.push(b);
        }
    }
    if raw.len() < need {
        return Err(bad("truncated scanlines"));
    }
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    if planes == 1 {
        let pal = palette
            .copied()
            .or(stored_palette)
            .ok_or_else(|| bad("8-bit image without a palette"))?;
        for y in 0..h as usize {
            for x in 0..w as usize {
                let idx = raw[y * line + x] as usize;
                let o = (y * w as usize + x) * 4;
                rgba[o..o + 3].copy_from_slice(&pal[idx * 3..idx * 3 + 3]);
                rgba[o + 3] = if masked && idx == 0 { 0 } else { 255 };
            }
        }
    } else {
        for y in 0..h as usize {
            for x in 0..w as usize {
                let o = (y * w as usize + x) * 4;
                for c in 0..3 {
                    rgba[o + c] = raw[y * line + c * bpl as usize + x];
                }
                rgba[o + 3] = 255;
            }
        }
    }
    Ok((w, h, rgba))
}

/// The palette stored at the end of an 8-bit PCX file.
fn pcx_palette(bytes: &[u8]) -> Option<[u8; 768]> {
    let t = bytes.len().checked_sub(769)?;
    (bytes.first() == Some(&0x0A) && bytes[t] == 0x0C).then(|| {
        let mut p = [0u8; 768];
        p.copy_from_slice(&bytes[t + 1..]);
        p
    })
}

fn load_skin(
    script_dir: &Path,
    script: &ImportScript,
    name: &str,
    masked: bool,
) -> Option<IrTexture> {
    let tex = script
        .textures
        .iter()
        .find(|t| t.name.eq_ignore_ascii_case(name))?;
    let bytes = std::fs::read(resolve_script_file(script_dir, &tex.file)?).ok()?;
    let palette = tex.palette.as_deref().and_then(|p| {
        let other = script
            .textures
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(p))?;
        pcx_palette(&std::fs::read(resolve_script_file(script_dir, &other.file)?).ok()?)
    });
    pcx_skin(&bytes, palette.as_ref(), &tex.name, tex.masked, masked)
}

fn pcx_skin(
    bytes: &[u8],
    palette: Option<&[u8; 768]>,
    name: &str,
    script_mask: bool,
    material_mask: bool,
) -> Option<IrTexture> {
    let masked = script_mask || material_mask;
    let (w, h, rgba) = decode_pcx(bytes, palette, masked).ok()?;
    let mut t = IrTexture::new(name);
    // glTF coalesces textures by name. Keep the script's default name.
    if material_mask && !script_mask {
        t.name.push_str("_masked");
    }
    t.width = w;
    t.height = h;
    t.masked = masked;
    t.mips = vec![IrTextureMip::new(w, h, rgba).ok()?];
    Some(t)
}

/// The skin of a model that no script imports, by file name: `X.pcx` next to
/// `X_d.3d`, else the only PCX whose name starts with `X` (8.3 names cut the
/// model's short: `warlor_d.3d` / `Warlord.pcx`).
fn skin_by_name(data_path: &Path, stem: &str) -> Option<(String, Vec<u8>)> {
    let base = stem
        .strip_suffix("_d")
        .or_else(|| stem.strip_suffix("_D"))?
        .to_ascii_lowercase();
    let dir = data_path.parent().unwrap_or(Path::new(""));
    let pcx = find_ci(dir, &format!("{base}.pcx")).or_else(|| {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        let mut hits = std::fs::read_dir(dir).ok()?.flatten().filter_map(|e| {
            let p = e.path();
            let name = p.file_name()?.to_str()?.to_ascii_lowercase();
            (base.len() >= 4 && name.starts_with(&base) && name.ends_with(".pcx")).then_some(p)
        });
        hits.next().filter(|_| hits.next().is_none())
    })?;
    Some((
        pcx.file_stem()?.to_str()?.to_owned(),
        std::fs::read(&pcx).ok()?,
    ))
}

/// Bake the script's placement into the mesh, as the engine draws it and as
/// the package reader does: `RotOrigin * ((v - MeshOrigin) * MeshScale)` on
/// the raw packed integers.
pub(super) fn place(mesh: &mut IrSkeletalMesh, sm: &ScriptMesh) {
    let axes = rotator_axes(sm.rotation[0], sm.rotation[1], sm.rotation[2]);
    let scale = sm.scale.unwrap_or([1.0; 3]);
    // `read_vertex_mesh` positions are the packed integers over (8, 8, 4).
    const UNPACK: [f32; 3] = [8.0, 8.0, 4.0];
    let xf = |p: [f32; 3], origin: [f32; 3]| {
        rotate_by_axes(
            &axes,
            std::array::from_fn(|k| (p[k] * UNPACK[k] - origin[k]) * scale[k]),
        )
    };
    for v in &mut mesh.vertices {
        v.position = xf(v.position, sm.origin);
    }
    for t in &mut mesh.morph_targets {
        for d in &mut t.position_deltas {
            *d = xf(*d, [0.0; 3]);
        }
    }
    for tri in &mut mesh.weapon_triangle_frames {
        for p in tri {
            *p = xf(*p, sm.origin);
        }
    }
    face_outward(mesh);
}

/// Re-wind the triangles like the package reader does, so they face outward
/// once exported, and give the mesh smooth normals to match.
fn face_outward(mesh: &mut IrSkeletalMesh) {
    for tri in mesh.indices.as_chunks_mut::<3>().0 {
        tri.swap(0, 1);
    }
    // Smooth normals, shared by corners at the same position. For a re-wound
    // triangle the outward normal is `(p2 - p0) x (p1 - p0)` (Unreal axes).
    let key = |p: [f32; 3]| p.map(f32::to_bits);
    let mut sums: std::collections::HashMap<[u32; 3], [f32; 3]> = Default::default();
    for tri in mesh.indices.as_chunks::<3>().0 {
        let [a, b, c] = tri.map(|i| mesh.vertices[i as usize].position);
        let (u, v) = (
            [c[0] - a[0], c[1] - a[1], c[2] - a[2]],
            [b[0] - a[0], b[1] - a[1], b[2] - a[2]],
        );
        let n = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        for p in [a, b, c] {
            let s = sums.entry(key(p)).or_default();
            *s = [s[0] + n[0], s[1] + n[1], s[2] + n[2]];
        }
    }
    for v in &mut mesh.vertices {
        let n = sums
            .get(&key(v.position))
            .copied()
            .unwrap_or([0.0, 0.0, 1.0]);
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if len > 1e-12 {
            v.normal = [n[0] / len, n[1] / len, n[2] / len];
        }
    }
}

/// The mesh of the import script at `path` to open: the one called `asset`,
/// else the first. A script that only runs other scripts (`MACRO PLAY`) is
/// followed when `asset` names a mesh one of them imports.
fn script_mesh(path: &Path, asset: Option<&str>) -> Result<(PathBuf, ImportScript, usize)> {
    let read = |p: &Path| -> Result<ImportScript> {
        Ok(parse_import_script(&String::from_utf8_lossy(
            &std::fs::read(p)?,
        )))
    };
    let pick = |script: &ImportScript| match asset {
        None => (!script.meshes.is_empty()).then_some(0),
        Some(a) => script
            .meshes
            .iter()
            .position(|m| m.name.eq_ignore_ascii_case(a)),
    };
    let script = read(path)?;
    if let Some(i) = pick(&script) {
        return Ok((path.to_path_buf(), script, i));
    }
    let dir = path.parent().unwrap_or(Path::new(""));
    let mut names: Vec<String> = script.meshes.iter().map(|m| m.name.clone()).collect();
    for played in &script.plays {
        let Some(other) = resolve_script_file(dir, played) else {
            continue;
        };
        let Ok(script) = read(&other) else { continue };
        if let Some(i) = pick(&script).filter(|_| asset.is_some()) {
            return Ok((other, script, i));
        }
        names.extend(script.meshes.iter().map(|m| m.name.clone()));
    }
    Err(ParseError::Unsupported(match (asset, script.plays.is_empty()) {
        (Some(a), _) => format!(
            "{} imports no mesh named {a}; it has: {}",
            path.display(),
            names.join(", ")
        ),
        (None, true) => format!(
            "{} imports no mesh (no MESH IMPORT ... DATAFILE= line)",
            path.display()
        ),
        (None, false) => format!(
            "{} only runs other import scripts ({}); open one of them, or name a mesh with --asset: {}",
            path.display(),
            script
                .plays
                .iter()
                .map(|p| base_name(p))
                .collect::<Vec<_>>()
                .join(", "),
            names.join(", ")
        ),
    }))
}

/// Open a loose model from a `.3d` file (either half) or an import script.
pub fn load_loose_model(path: &Path) -> Result<LooseModel> {
    load_loose_asset(path, None)
}

/// [`load_loose_model`], naming the mesh wanted from a 1995 "Unreal Resource"
/// file (which holds several).
pub fn load_loose_asset(path: &Path, asset: Option<&str>) -> Result<LooseModel> {
    let path = &std::path::absolute(path)?;
    if super::unreal_resource::is_unreal_resource_path(path) {
        return super::unreal_resource::load_resource_model(path, asset);
    }
    let is_script = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("mac") || e.eq_ignore_ascii_case("uc"));
    let (data_path, mut anim_path, found) = if is_script {
        let (spath, script, i) = script_mesh(path, asset)?;
        let dir = spath.parent().unwrap_or(Path::new(""));
        let m = &script.meshes[i];
        let data = resolve_script_file(dir, &m.data_file).ok_or_else(|| {
            ParseError::Unsupported(format!(
                "{} imports {}, which is not next to it",
                spath.display(),
                base_name(&m.data_file)
            ))
        })?;
        (data, None, Some((spath, script, i)))
    } else {
        let (data, anim) = pair_paths(path).ok_or_else(|| {
            ParseError::Unsupported(format!(
                "{} is not a UE1 vertex mesh name (expected X_d.3d / X_a.3d or DATAnn.3d / ANIVnn.3d)",
                path.display()
            ))
        })?;
        let found = find_script_for(&data, anim.as_deref());
        (data, anim, found)
    };

    if let Some((spath, script, i)) = &found {
        let name = &script.meshes[*i].anim_file;
        if (is_script || path == &data_path) && !name.is_empty() {
            let dir = spath.parent().unwrap_or(Path::new(""));
            anim_path =
                resolve_script_file(dir, name).or_else(|| anim_path.filter(|p| p.is_file()));
            if anim_path.is_none() {
                return Err(ParseError::Unsupported(format!(
                    "{} imports missing animation {}",
                    spath.display(),
                    base_name(name)
                )));
            }
        }
    }
    let anim_path = anim_path.ok_or_else(|| {
        ParseError::Unsupported(format!(
            "missing animation file for {}",
            data_path.display()
        ))
    })?;
    let data = std::fs::read(&data_path)?;
    let anim = std::fs::read(&anim_path).map_err(|e| {
        ParseError::Unsupported(format!(
            "cannot read animation {}: {e}",
            anim_path.display()
        ))
    })?;
    if anim.len() < 4 || anim[..2] == [0, 0] || data.get(2..4) == Some(&[0, 0]) {
        return Err(ParseError::Unsupported(format!(
            "{} has no usable animation frame",
            anim_path.display()
        )));
    }
    let mut mesh = super::read_vertex_mesh(&data, &anim).map_err(|e| {
        ParseError::Unsupported(format!(
            "{} with {}: {e}",
            data_path.display(),
            anim_path.display()
        ))
    })?;
    let stem = data_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("VertexMesh");
    mesh.name = stem
        .strip_suffix("_d")
        .or_else(|| stem.strip_suffix("_D"))
        .unwrap_or(stem)
        .to_string();
    let mut slot_textures = vec![None; mesh.materials.len()];

    let mut script_path = None;
    if let Some((spath, script, i)) = found {
        let sm = &script.meshes[i];
        mesh.name = sm.name.clone();
        let frames = mesh.morph_targets.len() as u32 + 1;
        mesh.morph_sequences = sm
            .sequences
            .iter()
            .filter(|s| s.start_frame < frames && s.num_frames > 0)
            .map(|s| IrMorphSequence {
                num_frames: s.num_frames.min(frames - s.start_frame),
                ..s.clone()
            })
            .collect();
        place(&mut mesh, sm);
        let dir = spath.parent().unwrap_or(Path::new(""));
        for (slot, mat) in mesh.materials.iter().enumerate() {
            let want = mat.skin_index.max(0) as u32;
            if let Some((_, tex)) = sm.skins.iter().rev().find(|(n, _)| *n == want) {
                slot_textures[slot] = load_skin(dir, &script, tex, mat.poly_flags & PF_MASKED != 0);
            }
        }
        script_path = Some(spath);
    } else {
        face_outward(&mut mesh);
        if let Some((name, bytes)) = skin_by_name(&data_path, stem) {
            let mut variants = [None, None];
            // No script: the one PCX named like the model is its skin, on the
            // texture slot (nearly) every triangle uses.
            let tris = |tex: i32| {
                mesh.sections
                    .iter()
                    .filter(|s| mesh.materials[s.material_index as usize].skin_index == tex)
                    .map(|s| s.index_count)
                    .sum::<u32>()
            };
            let total = mesh.indices.len() as u32;
            for (slot, mat) in mesh.materials.iter().enumerate() {
                if tris(mat.skin_index) * 10 >= total * 9 {
                    let masked = mat.poly_flags & PF_MASKED != 0;
                    slot_textures[slot] = variants[masked as usize]
                        .get_or_insert_with(|| pcx_skin(&bytes, None, &name, false, masked))
                        .clone();
                }
            }
        }
    }

    Ok(LooseModel {
        mesh,
        slot_textures,
        data_path,
        anim_path: Some(anim_path),
        script: script_path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::test_dir;

    const WOMAN: &str = r#"
MESH IMPORT MESH=Woman ANIVFILE=\UNREAL\MODELS\ANIV_WOM.3D DATAFILE=\UNREAL\MODELS\DATA_WOM.3D
MESH ORIGIN MESH=Woman X=-176 Y=250 Z=80 YAW=64
MESH SEQUENCE MESH=Woman SEQ=All  STARTFRAME=0  NUMFRAMES=109
MESH SEQUENCE MESH=Woman SEQ=Walk STARTFRAME=0  NUMFRAMES=30
TEXTURE IMPORT NAME=JWoman1 FILE=\UNREAL\MODELS\JWOMAN1.PCX FAMILY=Skins FLAGS=2 ; Masked
TEXTURE IMPORT NAME=JWoman2 FILE=\UNREAL\MODELS\JWOMAN2.PCX FAMILY=Skins FLAGS=2 PALETTE=JWoman1
MESHMAP NEW   MESHMAP=PWoman MESH=Woman ; Assign name and mesh to new sprite
MESHMAP SCALE MESHMAP=PWoman X=0.035 Y=0.035 Z=0.070
MESHMAP SETTEXTURE MESHMAP=PWoman NUM=5 TEXTURE=JWoman1 ; Apply textures
MESHMAP SETTEXTURE MESHMAP=PWoman NUM=8 TEXTURE=JWoman2
"#;

    #[test]
    fn parses_1995_import_script() {
        let s = parse_import_script(WOMAN);
        assert_eq!(s.meshes.len(), 1);
        let m = &s.meshes[0];
        assert_eq!(m.name, "Woman");
        assert_eq!(base_name(&m.data_file), "DATA_WOM.3D");
        assert_eq!(base_name(&m.anim_file), "ANIV_WOM.3D");
        assert_eq!(m.origin, [-176.0, 250.0, 80.0]);
        assert_eq!(m.rotation, [0, 16384, 0]);
        assert_eq!(m.scale, Some([0.035, 0.035, 0.070]));
        assert_eq!(m.sequences.len(), 2);
        assert_eq!(m.sequences[1].name, "Walk");
        assert_eq!(m.sequences[1].num_frames, 30);
        assert_eq!(
            m.skins,
            vec![(5, "JWoman1".to_string()), (8, "JWoman2".to_string())]
        );
        assert_eq!(s.textures.len(), 2);
        assert!(s.textures[0].masked);
        assert_eq!(s.textures[1].palette.as_deref(), Some("JWoman1"));
    }

    #[test]
    fn reads_rigged_imports_and_skins_set_in_code() {
        let text = "#exec MESH  MODELIMPORT MESH=BugMesh MODELFILE=Models\\Bug.PSK LODSTYLE=10\n\
                    #EXEC MESHMAP SETTEXTURE MESHMAP=BugMesh NUM=2 TEXTURE=BugTex\n\
                    event PostBeginPlay()\n{\n    if (FRand() < 0.5)\n\
                    \tSkins[0] = Texture'BugTex1';\n    else\n        skins[0] = texture'BugTex2';\n\
                    // skins[1] = texture'Old';\n    skins[3]=texture'Pkg.Group.Shell';\n}\n";
        let s = parse_import_script(text);
        assert_eq!(s.meshes[0].name, "BugMesh");
        assert_eq!(s.meshes[0].data_file, "Models\\Bug.PSK");
        assert_eq!(s.meshes[0].skins, vec![(2, "BugTex".to_string())]);
        assert_eq!(
            script_code_skins(text),
            vec![(0, "BugTex1".to_string()), (3, "Shell".to_string())]
        );
    }

    #[test]
    fn parses_exec_lines_and_quoted_values() {
        let s = parse_import_script(
            "#exec MESH IMPORT MESH=Foo ANIVFILE=MODELS\\Foo_a.3d DATAFILE=\"MODELS\\Foo d.3d\"\n",
        );
        assert_eq!(s.meshes[0].data_file, "MODELS\\Foo d.3d");
    }

    fn pcx(w: u16, h: u16, pixels: &[u8], palette: Option<[u8; 768]>) -> Vec<u8> {
        let mut b = vec![0u8; 128];
        b[0] = 0x0A;
        b[1] = 5;
        b[2] = 1;
        b[3] = 8;
        b[8..10].copy_from_slice(&(w - 1).to_le_bytes());
        b[10..12].copy_from_slice(&(h - 1).to_le_bytes());
        b[65] = 1;
        b[66..68].copy_from_slice(&w.to_le_bytes());
        for &p in pixels {
            if p >= 0xC0 {
                b.push(0xC1);
            }
            b.push(p);
        }
        if let Some(pal) = palette {
            b.push(0x0C);
            b.extend_from_slice(&pal);
        }
        b
    }

    #[test]
    fn rejects_truncated_pcx_scanlines() {
        let pal = [0; 768];
        for (stored, borrowed) in [(Some(pal), None), (None, Some(&pal))] {
            let file = pcx(2, 2, &[1, 2, 3], stored);
            let err = decode_pcx(&file, borrowed, false).unwrap_err();
            assert!(err.to_string().contains("truncated"));
        }
        let bare = pcx(32, 32, &[0x0c; 1024], None);
        assert!(decode_pcx(&bare, Some(&pal), false).is_ok());
        let mut rgb = pcx(2, 1, &[1, 2, 3, 4, 5], None);
        rgb[65] = 3;
        assert!(decode_pcx(&rgb, None, false).is_err());
    }

    #[test]
    fn decodes_paletted_pcx_with_mask_and_borrowed_palette() {
        let mut pal = [0u8; 768];
        pal[3..6].copy_from_slice(&[10, 20, 30]);
        pal[0xC5 * 3..0xC5 * 3 + 3].copy_from_slice(&[1, 2, 3]);
        let file = pcx(2, 2, &[0, 1, 0xC5, 1], Some(pal));
        let (w, h, rgba) = decode_pcx(&file, None, true).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(&rgba[0..4], &[0, 0, 0, 0]);
        assert_eq!(&rgba[4..8], &[10, 20, 30, 255]);
        assert_eq!(&rgba[8..12], &[1, 2, 3, 255]);
        // No palette of its own: borrow one (PALETTE=Other).
        let bare = pcx(2, 2, &[1, 1, 1, 1], None);
        assert!(decode_pcx(&bare, None, false).is_err());
        let (_, _, rgba) = decode_pcx(&bare, Some(&pal), false).unwrap();
        assert_eq!(&rgba[0..4], &[10, 20, 30, 255]);
    }

    fn loose_pair(dir: &Path) -> (PathBuf, PathBuf) {
        std::fs::create_dir_all(dir).unwrap();
        // One triangle, three vertices, two frames.
        let mut data = vec![0u8; 48];
        data[0] = 1;
        data[2] = 3;
        data.extend_from_slice(&[0, 0, 1, 0, 2, 0, 0, 0, 0, 0, 255, 0, 0, 255, 5, 0]);
        let mut anim = vec![2, 0, 12, 0];
        anim.extend_from_slice(&[8, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0x40, 0]);
        anim.extend_from_slice(&[16, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0x40, 0]);
        let pair = (dir.join("DATA_WOM.3D"), dir.join("ANIV_WOM.3D"));
        std::fs::write(&pair.0, data).unwrap();
        std::fs::write(&pair.1, anim).unwrap();
        pair
    }

    #[test]
    fn loose_models_require_a_frame() {
        let dir = test_dir("frame");
        let (data, anim) = loose_pair(&dir);
        let unpaired = dir.join("Solo_d.3d");
        std::fs::copy(&data, &unpaired).unwrap();
        let err = load_loose_model(&unpaired).unwrap_err().to_string();
        assert!(err.contains("Solo_a.3d"), "{err}");
        let script = dir.join("Woman.mac");
        std::fs::write(&script, WOMAN).unwrap();
        let mut frame = std::fs::read(&anim).unwrap();
        frame[0] = 1;
        std::fs::remove_file(&anim).unwrap();
        for bytes in [
            None,
            Some(&[][..]),
            Some(&[0, 0, 12, 0][..]),
            Some(&frame[..8]),
        ] {
            if let Some(bytes) = bytes {
                std::fs::write(&anim, bytes).unwrap();
            }
            for path in [&script, &data] {
                let err = load_loose_model(path).unwrap_err().to_string();
                assert!(err.contains("ANIV_WOM.3D"), "{err}");
            }
        }
        std::fs::write(&anim, &frame[..16]).unwrap();
        assert!(load_loose_model(&script)
            .unwrap()
            .mesh
            .morph_targets
            .is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn discovered_animation_yields_to_an_explicit_selection() {
        let dir = test_dir("aniv");
        let (data, anim) = loose_pair(&dir);
        let script = dir.join("Woman.mac");
        std::fs::write(&script, WOMAN.replace("ANIV_WOM.3D", "Other.3D")).unwrap();
        std::fs::copy(&anim, dir.join("Other.3D")).unwrap();
        let mut single = std::fs::read(&anim).unwrap();
        single[0] = 1;
        std::fs::write(&anim, &single[..16]).unwrap();
        for (path, frames) in [(&data, 2), (&script, 2), (&anim, 1)] {
            let mesh = load_loose_model(path).unwrap().mesh;
            assert_eq!(mesh.morph_sequences[0].num_frames, frames);
            assert_eq!(mesh.morph_targets.len(), frames as usize - 1);
        }
        std::fs::remove_file(dir.join("Other.3D")).unwrap();
        assert!(load_loose_model(&data)
            .unwrap()
            .mesh
            .morph_targets
            .is_empty());
        assert!(load_loose_model(&script)
            .unwrap_err()
            .to_string()
            .contains("Other.3D"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_script_naming_the_neighbouring_animation_wins() {
        let dir = test_dir("shared");
        let (data, anim) = loose_pair(&dir);
        // Sorts before Woman.mac and imports the same data with one frame.
        let other = WOMAN.replace("ANIV_WOM.3D", "Other.3D");
        std::fs::write(dir.join("Menu.mac"), other).unwrap();
        let mut single = std::fs::read(&anim).unwrap();
        single[0] = 1;
        std::fs::write(dir.join("Other.3D"), &single[..16]).unwrap();
        std::fs::write(dir.join("Woman.mac"), WOMAN).unwrap();
        let model = load_loose_model(&data).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(model.script.unwrap().file_name().unwrap(), "Woman.mac");
        assert_eq!(model.mesh.morph_targets.len(), 1);
    }

    #[test]
    fn bare_script_finds_models_subdirectory() {
        if std::env::var_os("UNREALIZER_BARE_SCRIPT_TEST").is_some() {
            for name in ["Woman.mac", "./Woman.mac"] {
                assert_eq!(
                    load_loose_model(Path::new(name)).unwrap().mesh.name,
                    "Woman"
                );
            }
            return;
        }
        let dir = test_dir("bare");
        loose_pair(&dir.join("Models"));
        std::fs::write(dir.join("Woman.mac"), WOMAN).unwrap();
        assert_eq!(
            load_loose_model(&dir.join("Woman.mac")).unwrap().mesh.name,
            "Woman"
        );
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .current_dir(&dir)
            .env("UNREALIZER_BARE_SCRIPT_TEST", "1")
            .arg("--exact")
            .arg(std::thread::current().name().unwrap())
            .output()
            .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(run.status.success(), "{run:?}");
    }

    #[test]
    fn mixed_pcx_slots_keep_distinct_alpha_with_and_without_script() {
        let dir = test_dir("mixed-pcx");
        let (data, anim) = loose_pair(&dir);
        let mut bytes = std::fs::read(&data).unwrap();
        bytes[0] = 2;
        bytes.extend_from_within(48..64);
        bytes[64 + 6] = 3;
        let skin = pcx(2, 1, &[0, 1], Some([0; 768]));
        let bare = dir.join("Woman_d.3d");
        std::fs::write(&bare, &bytes).unwrap();
        std::fs::copy(anim, dir.join("Woman_a.3d")).unwrap();
        std::fs::write(dir.join("Woman.pcx"), &skin).unwrap();
        let plain = load_loose_model(&bare).unwrap();
        std::fs::write(&data, bytes).unwrap();
        std::fs::write(dir.join("JWOMAN1.PCX"), skin).unwrap();
        std::fs::write(dir.join("Woman.mac"), WOMAN.replace("FLAGS=2", "")).unwrap();
        let scripted = load_loose_model(&data).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(scripted.script.is_some());
        for model in [plain, scripted] {
            let [opaque, masked] = [0usize, 1].map(|i| model.slot_textures[i].as_ref().unwrap());
            assert_eq!(opaque.mips[0].pixels[3], 255);
            assert_eq!(masked.mips[0].pixels[3], 0);
            assert_eq!(masked.mips[0].pixels[7], 255);
            assert!(!opaque.masked && masked.masked);
            assert_ne!(opaque.name, masked.name);
        }
    }

    #[test]
    fn last_skin_assignment_wins() {
        let dir = test_dir("reskin");
        let (data, _) = loose_pair(&dir);
        let script = format!("{WOMAN}MESHMAP SETTEXTURE MESHMAP=PWoman NUM=5 TEXTURE=JWoman2");
        std::fs::write(dir.join("Woman.mac"), script).unwrap();
        for i in [1, 2] {
            std::fs::write(
                dir.join(format!("JWOMAN{i}.PCX")),
                pcx(1, 1, &[1], Some([0; 768])),
            )
            .unwrap();
        }
        let model = load_loose_model(&data).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(model.slot_textures[0].as_ref().unwrap().name, "JWoman2");
    }

    #[test]
    fn suffix_pairs_take_priority_over_legacy_prefixes() {
        let dir = test_dir("pair");
        for stem in ["DataBot", "AnivBot"] {
            let d = dir.join(format!("{stem}_d.3d"));
            let a = dir.join(format!("{stem}_a.3d"));
            std::fs::write(&d, []).unwrap();
            std::fs::write(&a, []).unwrap();
            assert_eq!(animation_path(&d).as_ref(), Some(&a));
            for path in [&d, &a] {
                assert_eq!(pair_paths(path).unwrap(), (d.clone(), Some(a.clone())));
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pairs_1995_dev_names_and_finds_their_script() {
        let dir = test_dir("loose");
        loose_pair(&dir);
        let mut pal = [0u8; 768];
        pal[3..6].copy_from_slice(&[200, 100, 50]);
        std::fs::write(dir.join("JWOMAN1.PCX"), pcx(2, 2, &[1, 1, 1, 1], Some(pal))).unwrap();
        std::fs::write(dir.join("JWOMAN2.PCX"), pcx(2, 2, &[1, 1, 1, 1], None)).unwrap();
        std::fs::write(dir.join("WOMAN.MAC"), WOMAN).unwrap();

        let (d, a) = pair_paths(&dir.join("ANIV_WOM.3D")).unwrap();
        assert!(d.ends_with("DATA_WOM.3D"));
        assert!(a.unwrap().ends_with("ANIV_WOM.3D"));
        assert!(is_loose_model_path(&dir.join("WOMAN.MAC")));

        for open in ["DATA_WOM.3D", "ANIV_WOM.3D", "WOMAN.MAC"] {
            let m = load_loose_model(&dir.join(open)).unwrap();
            assert_eq!(m.mesh.meters_per_uu, crate::ir::METERS_PER_UU_UE1_UE2);
            assert_eq!(m.mesh.name, "Woman", "{open}");
            assert_eq!(m.mesh.morph_targets.len(), 1);
            // NUMFRAMES past the end is clamped to the frames present.
            assert_eq!(m.mesh.morph_sequences[0].num_frames, 2);
            assert_eq!(m.mesh.morph_sequences[1].name, "Walk");
            // Placed like the engine draws it: scaled by MESHMAP SCALE.
            let x = m
                .mesh
                .vertices
                .iter()
                .map(|v| v.position[0].abs())
                .fold(0.0, f32::max);
            assert!(x > 0.0 && x < 20.0, "{x}");
            // Texture slot 5 (skin NUM=5) gets JWoman1's colours.
            let tex = m.slot_textures[0].as_ref().expect("skin");
            assert_eq!(tex.name, "JWoman1");
            assert_eq!(&tex.mips[0].pixels[0..4], &[200, 100, 50, 255]);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn psk_skins_come_from_the_class_script_beside_the_model_folder() {
        use crate::ir::IrMeshMaterial;
        let dir = std::env::temp_dir().join(format!("unrealizer-pskskin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["Classes", "Models", "Textures"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let mut pal = [0u8; 768];
        pal[3..6].copy_from_slice(&[10, 20, 30]);
        std::fs::write(
            dir.join("Textures/torso.pcx"),
            pcx(2, 2, &[1, 1, 1, 1], Some(pal)),
        )
        .unwrap();
        pal[3..6].copy_from_slice(&[40, 50, 60]);
        std::fs::write(
            dir.join("Textures/face.pcx"),
            pcx(2, 2, &[1, 1, 1, 1], Some(pal)),
        )
        .unwrap();
        std::fs::write(
            dir.join("Classes/Body.uc"),
            "class Body extends Actor;\n\
             #exec MESH MODELIMPORT MESH=BodyMesh MODELFILE=models\\body.PSK LODSTYLE=10\n\
             #EXEC TEXTURE IMPORT NAME=Tex0 FILE=TEXTURES\\torso.pcx GROUP=Skins\n\
             #EXEC TEXTURE IMPORT NAME=Tex3 FILE=TEXTURES\\face.pcx GROUP=Skins\n\
             #EXEC TEXTURE IMPORT NAME=Gone FILE=TEXTURES\\gone.pcx GROUP=Skins\n\
             #EXEC MESHMAP SETTEXTURE MESHMAP=BodyMesh NUM=0 TEXTURE=Tex0\n\
             #EXEC MESHMAP SETTEXTURE MESHMAP=BodyMesh NUM=5 TEXTURE=Tex0\n\
             #EXEC MESHMAP SETTEXTURE MESHMAP=BodyMesh NUM=6 TEXTURE=Tex3\n\
             #EXEC MESHMAP SETTEXTURE MESHMAP=BodyMesh NUM=2 TEXTURE=Gone\n",
        )
        .unwrap();
        // Material order differs from texture slot order, as ActorX writes it.
        let mut mesh = IrSkeletalMesh::new("Body");
        mesh.materials = [0, 5, 6, 2, 4]
            .into_iter()
            .map(|skin_index| IrMeshMaterial {
                skin_index,
                ..Default::default()
            })
            .collect();
        let skins = psk_script_skins(&dir.join("Models/Body.psk"), &mesh);
        let px = |i: usize| skins[i].as_ref().map(|t| t.mips[0].pixels[0]);
        assert_eq!((px(0), px(1), px(2)), (Some(10), Some(10), Some(40)));
        // A named file that is missing and a slot the script never sets stay empty.
        assert!(skins[3].is_none() && skins[4].is_none());
        // No script names this model: nothing is paired.
        let other = psk_script_skins(&dir.join("Models/Other.psk"), &mesh);
        assert!(other.iter().all(Option::is_none));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_class_scripts_beside_the_models_and_follows_played_scripts() {
        let root = std::env::temp_dir().join(format!("unrealizer-tree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (models, classes) = (root.join("Models"), root.join("Classes"));
        std::fs::create_dir_all(&models).unwrap();
        std::fs::create_dir_all(&classes).unwrap();
        // One triangle on texture slot 1, three vertices, one frame.
        let mut data = vec![0u8; 48];
        data[0] = 1;
        data[2] = 3;
        data.extend_from_slice(&[0, 0, 1, 0, 2, 0, 0, 0, 0, 0, 255, 0, 0, 255, 1, 0]);
        let mut anim = vec![1, 0, 12, 0];
        anim.extend_from_slice(&[8, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0x40, 0]);
        for name in ["cow", "fly"] {
            std::fs::write(models.join(format!("{name}_d.3d")), &data).unwrap();
            std::fs::write(models.join(format!("{name}_a.3d")), &anim).unwrap();
        }
        let mut pal = [0u8; 768];
        pal[3..6].copy_from_slice(&[200, 100, 50]);
        std::fs::write(models.join("Cow.pcx"), pcx(2, 2, &[1, 1, 1, 1], Some(pal))).unwrap();
        // A class script bundle: text, though it has a package's extension.
        let script = r#"class Cow expands Pawn;
#exec MESH IMPORT MESH=Fly ANIVFILE=..\MODELS\fly_a.3D DATAFILE=..\MODELS\fly_d.3D
#exec MESH IMPORT MESH=Cow ANIVFILE=..\MODELS\Cow_a.3D DATAFILE=..\MODELS\Cow_d.3D X=0 Y=0 Z=0
#exec MESH ORIGIN MESH=Cow X=0 Y=100 Z=-120 YAW=64
#exec MESH SEQUENCE MESH=Cow SEQ=Still STARTFRAME=0 NUMFRAMES=1
#exec TEXTURE IMPORT NAME=JCow1 FILE=..\MODELS\Cow.PCX FAMILY=Skins FLAGS=2
#exec MESHMAP SCALE MESHMAP=Cow X=0.08 Y=0.08 Z=0.16
#exec MESHMAP SETTEXTURE MESHMAP=Cow NUM=1 TEXTURE=JCow1
"#;
        std::fs::write(classes.join("Pawn.u"), script).unwrap();
        // A compiled package in the same folder is not read as text.
        std::fs::write(
            classes.join("Engine.u"),
            [0xC1, 0x83, 0x2A, 0x9E, 0, 0, 0, 0],
        )
        .unwrap();

        let m = load_loose_model(&models.join("cow_d.3d")).unwrap();
        assert_eq!(m.mesh.name, "Cow");
        assert!(m.script.as_ref().unwrap().ends_with("Pawn.u"));
        assert_eq!(m.mesh.morph_sequences[0].name, "Still");
        assert_eq!(m.slot_textures[0].as_ref().expect("skin").name, "JCow1");
        let facing_out = m.mesh.indices;

        // No script imports this one: the PCX named like it is its skin.
        std::fs::write(models.join("warlor_d.3d"), &data).unwrap();
        std::fs::write(models.join("warlor_a.3d"), &anim).unwrap();
        std::fs::write(
            models.join("Warlord.pcx"),
            pcx(2, 2, &[1, 1, 1, 1], Some(pal)),
        )
        .unwrap();
        let m = load_loose_model(&models.join("warlor_d.3d")).unwrap();
        assert!(m.script.is_none());
        assert_eq!(m.slot_textures[0].as_ref().expect("skin").name, "Warlord");
        // It faces the same way as a model a script imports.
        assert_eq!(m.mesh.indices, facing_out);
        // Two candidates: no pairing.
        std::fs::write(
            models.join("Warlord2.pcx"),
            pcx(2, 2, &[1, 1, 1, 1], Some(pal)),
        )
        .unwrap();
        let m = load_loose_model(&models.join("warlor_d.3d")).unwrap();
        assert!(m.slot_textures[0].is_none());

        // A script that only plays others: a clear message, or the named mesh.
        std::fs::write(models.join("cow.mac"), script.replace("#exec ", "")).unwrap();
        let all = models.join("models.mac");
        std::fs::write(
            &all,
            "MACRO PLAY FILE=\\Unreal\\Models\\Cow.mac NAME=TempMac\nMACRO PLAY FILE=\\Unreal\\Models\\Gone.mac\n",
        )
        .unwrap();
        let err = load_loose_model(&all).unwrap_err().to_string();
        assert!(err.contains("only runs other import scripts"), "{err}");
        assert!(err.contains("Cow.mac") && err.contains("Fly, Cow"), "{err}");
        let m = load_loose_asset(&all, Some("cow")).unwrap();
        assert_eq!(m.mesh.name, "Cow");
        assert!(m.script.unwrap().ends_with("cow.mac"));
        let err = load_loose_asset(&all, Some("Horse"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("no mesh named Horse"), "{err}");
        // `asset` also picks among the meshes of one script.
        let m = load_loose_asset(&models.join("cow.mac"), Some("Cow")).unwrap();
        assert_eq!(m.mesh.name, "Cow");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn place_transforms_weapon_triangle_frames_like_vertices() {
        let mut mesh = IrSkeletalMesh::new("PlacedWeapon");
        mesh.vertices = vec![
            crate::ir::IrVertex::new([1.0, 2.0, 3.0], [0.0, 0.0]),
            crate::ir::IrVertex::new([4.0, 2.0, 3.0], [0.0, 0.0]),
            crate::ir::IrVertex::new([1.0, 5.0, 3.0], [0.0, 0.0]),
        ];
        mesh.indices = vec![0, 1, 2];
        mesh.weapon_triangle_frames = vec![[[1.0, 2.0, 3.0], [4.0, 2.0, 3.0], [1.0, 5.0, 3.0]]];
        let sm = ScriptMesh {
            name: "PlacedWeapon".into(),
            data_file: String::new(),
            anim_file: String::new(),
            origin: [4.0, 8.0, 2.0],
            rotation: [0, 16384, 0],
            scale: Some([0.5, 0.5, 0.5]),
            sequences: Vec::new(),
            skins: Vec::new(),
        };
        place(&mut mesh, &sm);
        assert_eq!(
            mesh.weapon_triangle_frames[0],
            [
                mesh.vertices[0].position,
                mesh.vertices[1].position,
                mesh.vertices[2].position,
            ]
        );
    }
}
