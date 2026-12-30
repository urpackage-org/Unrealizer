// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UT2004 character install: the files `ucc make` turns into a playable
//! player model.
//!
//! A hand-written `.ukx` would need the engine's `FStaticLODModel` render
//! data, whose skinning stream format is undocumented (UEViewer does not
//! decode it either). So instead of writing the package, Unrealizer writes
//! the sources UT2004's own compiler imports, exactly as a modder would:
//!
//! ```text
//! <Name>/Classes/<Name>.uc      #exec MESH MODELIMPORT / ORIGIN / SCALE /
//!                               DEFAULTANIM, TEXTURE IMPORT, MESHMAP SETTEXTURE
//! <Name>/Models/<Name>.psk      the mesh (ActorX)
//! <Name>/Textures/<Tex>.tga     skins that are not already in the game
//! System/<Name>.upl             player record (character menu entry)
//! ```
//!
//! After `ucc make` builds `System/<Name>.u`, the character is in the menu.
//! Animations are not copied: the mesh links the base character's
//! `MeshAnimation` (e.g. `HumanFemaleA.BipedFemaleA`), which works because a
//! mixed character keeps its base's skeleton.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::export::psa::export_psa;
use crate::export::psk::export_psk;
use crate::ir::closure::CharacterClosure;
use crate::ir::IrTexture;
use crate::mixer::weapon::{MixedFireMode, MixedWeapon, PROJECTILE_PROPERTIES};
use crate::package::Package;
use crate::script::compile::{
    check_package_name, ini_has_line, plan as plan_compile, run_registered_with, Diagnostic,
};

/// Where the mesh's animations come from: `package` is loaded from
/// `Animations/<package>.ukx` and `animation` is its `MeshAnimation` export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimationLink {
    pub package: String,
    pub animation: String,
}

pub(super) fn check_player_name(root: &Path, name: &str) -> Result<()> {
    let system = root.join("System");
    let entries = match std::fs::read_dir(&system) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let own = system.join(format!("{name}.upl"));
    for entry in entries {
        let path = entry?.path();
        if path == own
            || !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("upl"))
            || !path.is_file()
        {
            continue;
        }
        let bytes = std::fs::read(&path)?;
        if crate::ut2004_port::upl::parse_upl(&String::from_utf8_lossy(&bytes))
            .iter()
            .any(|r| r.name().eq_ignore_ascii_case(name))
        {
            return Err(crate::error::ParseError::Unsupported(format!(
                "Player {name} already exists in {}",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Steps after the files are in place. The ini step is left out when
/// `root`'s `System/UT2004.ini` already lists the package.
pub fn build_steps(root: &Path, name: &str) -> Vec<String> {
    let ini = std::fs::read(root.join("System").join("UT2004.ini")).unwrap_or_default();
    let listed = ini_has_line(&ini, "Editor.EditorEngine", &format!("EditPackages={name}"));
    let mut steps = Vec::new();
    if !listed {
        steps.push(format!(
            "In System/UT2004.ini, under [Editor.EditorEngine], add EditPackages={name} after the last EditPackages= line"
        ));
    }
    if root.join("System").join(format!("{name}.u")).is_file() {
        steps.push(format!(
            "Move System/{name}.u aside before rebuilding. Restore it if the build fails."
        ));
    }
    steps.push(format!(
        "From the System folder run `ucc make` (Windows) or `./ucc-bin make` (Linux) to build System/{name}.u"
    ));
    steps.push(format!("Pick \"{name}\" in the character menu"));
    steps
}

/// Uncompressed 32-bit TGA, bottom-up rows (the layout every UE2 importer reads).
fn encode_tga(texture: &IrTexture) -> Option<Vec<u8>> {
    let mip = texture.base()?;
    let (w, h) = (mip.width as usize, mip.height as usize);
    if mip.pixels.len() != w * h * 4 || w > u16::MAX as usize || h > u16::MAX as usize {
        return None;
    }
    let mut out = vec![0u8; 18];
    out[2] = 2; // uncompressed true-colour
    out[12..14].copy_from_slice(&(w as u16).to_le_bytes());
    out[14..16].copy_from_slice(&(h as u16).to_le_bytes());
    out[16] = 32;
    out[17] = 8; // 8 alpha bits, bottom-left origin
    for row in (0..h).rev() {
        for px in mip.pixels[row * w * 4..(row + 1) * w * 4]
            .as_chunks::<4>()
            .0
        {
            out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }
    Some(out)
}

/// What the game already ships, so an install references it instead of
/// copying it. [`stock_content`] reads it from a UT2004 folder.
#[derive(Debug, Clone, Default)]
pub struct StockContent {
    /// Texture names in `Textures/PlayerSkins.utx`.
    pub player_skins: HashSet<String>,
    /// `Portrait=` of the stock record the mix's face comes from.
    pub portrait: Option<String>,
    /// `species=` of the stock record the mix's body comes from
    /// (`xGame.SPECIES_Merc`); it picks voices and team skins.
    pub species: Option<String>,
}

/// Stock skins in `root`, plus the species of the stock player record whose
/// `Mesh=` is `base_mesh` and the portrait of the one whose `Mesh=` is
/// `face_mesh` (both like `HumanFemaleA.EgyptFemaleA`). Missing or
/// unreadable files give an empty result.
pub fn stock_content(
    root: &Path,
    base_mesh: Option<&str>,
    face_mesh: Option<&str>,
) -> StockContent {
    let mut out = StockContent::default();
    if let Ok(data) = std::fs::read(root.join("Textures").join("PlayerSkins.utx")) {
        if let Ok(pkg) = Package::parse(&data) {
            out.player_skins = pkg.exports.iter().map(|e| e.object_name.clone()).collect();
        }
    }
    let Ok(dir) = std::fs::read_dir(root.join("System")) else {
        return out;
    };
    let mut upls: Vec<PathBuf> = dir
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("upl")))
        .collect();
    upls.sort();
    let records: Vec<String> = upls
        .iter()
        .filter_map(|p| std::fs::read(p).ok())
        .flat_map(|b| {
            String::from_utf8_lossy(&b)
                .lines()
                .filter(|l| l.trim_start().starts_with("Player="))
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect();
    let field = |mesh: Option<&str>, key: &str| {
        let mesh = mesh?;
        records
            .iter()
            .find(|l| upl_field(l, "Mesh").is_some_and(|m| m.eq_ignore_ascii_case(mesh)))
            .and_then(|l| upl_field(l, key))
            .map(str::to_string)
    };
    out.portrait = field(face_mesh, "Portrait");
    out.species = field(base_mesh, "Species");
    out
}

/// The value of `key=` in a `Player=(...)` record line.
fn upl_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let body = line.split_once('(')?.1;
    body.split(',').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case(key)
            .then(|| v.trim().trim_end_matches(')').trim_matches('"'))
    })
}

/// Alpha encoding mode for an imported UT2004 texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TexAlpha {
    Opaque,
    Alpha,
    Masked,
}

impl TexAlpha {
    fn from_tex(t: &IrTexture) -> Self {
        if t.alpha_texture {
            Self::Alpha
        } else if t.masked {
            Self::Masked
        } else {
            Self::Opaque
        }
    }

    fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Alpha, _) | (_, Self::Alpha) => Self::Alpha,
            (Self::Masked, _) | (_, Self::Masked) => Self::Masked,
            _ => Self::Opaque,
        }
    }

    fn dxt_flags(self) -> &'static str {
        match self {
            Self::Alpha => "DXT=5 ALPHA=1",
            Self::Masked => "DXT=5 FLAGS=2",
            Self::Opaque => "DXT=1 ALPHA=0",
        }
    }
}

/// One mesh slot's texture as the import script names it.
enum SlotTexture {
    /// Written as `<Name>/Textures/<tex>.tga` and imported into the package.
    Imported(String, Vec<u8>, TexAlpha),
    /// A stock skin the game already has (`PlayerSkins.<tex>`).
    Stock(String),
    None,
}

impl SlotTexture {
    fn is_face(&self) -> bool {
        match self {
            SlotTexture::Imported(n, _, _) | SlotTexture::Stock(n) => {
                let n = n.to_ascii_lowercase();
                n.contains("head") || n.contains("face")
            }
            SlotTexture::None => false,
        }
    }
}

/// A texture name `ucc make` keeps as is: UE2 names hold at most 63
/// characters (`NAME_SIZE` 64 with the terminator) and longer ones are cut,
/// which breaks references to the full name (e.g. UT3's
/// `T_CH_Krall_MHead01_D01_V01_SK1__MI_CH_Krall_MHead01_V01__opacity`).
fn import_name(raw: &str) -> String {
    let mut name = super::sanitize_name(raw);
    name.truncate(63);
    name
}

fn unique_import(base: &str, team: bool, used: &mut HashSet<String>) -> String {
    let limit = if team { 61 } else { 63 };
    let mut name = base.to_owned();
    name.truncate(limit);
    let mut suffix = 0;
    loop {
        let key = name.to_ascii_lowercase();
        if !used.contains(&key) && (!team || (0..4).all(|i| !used.contains(&format!("{key}_{i}"))))
        {
            if team {
                used.extend((0..4).map(|i| format!("{key}_{i}")));
            }
            used.insert(key);
            return name;
        }
        suffix += 1;
        let tail = format!("_{suffix}");
        name = base.to_owned();
        name.truncate(limit - tail.len());
        name.push_str(&tail);
    }
}

/// Import names for the textures of one package. Slots showing the same
/// picture share a name; another picture of that name gets its own.
#[derive(Default)]
struct PictureImports {
    used: HashSet<String>,
    /// Raw name, picture and import name.
    done: Vec<(String, Option<Vec<u8>>, String)>,
}

impl PictureImports {
    /// The import name for `raw`, and whether it is a new one.
    fn name(&mut self, raw: &str, picture: Option<&[u8]>) -> (String, bool) {
        let known = self
            .done
            .iter()
            .find(|(name, other, _)| name == raw && other.as_deref() == picture);
        if let Some((_, _, import)) = known {
            return (import.clone(), false);
        }
        let import = unique_import(&import_name(raw), false, &mut self.used);
        self.done
            .push((raw.into(), picture.map(<[u8]>::to_vec), import.clone()));
        (import, true)
    }
}

/// Red, blue, green and gold skins for one mesh slot (UT2004 team order).
/// `neutral` replaces a stock `PlayerSkins` reference, which cannot take new
/// `_<team>` siblings, with an imported copy.
pub struct SlotTeamSkins {
    pub slot: usize,
    pub teams: [IrTexture; 4],
    pub neutral: Option<IrTexture>,
}

/// The skin name of each mesh slot, as [`character_files`] resolves it.
pub fn slot_texture_names(closure: &CharacterClosure) -> Vec<Option<String>> {
    let slot_count = closure
        .character
        .mesh
        .materials
        .len()
        .max(closure.materials.len());
    (0..slot_count)
        .map(|i| {
            closure
                .materials
                .get(i)
                .and_then(Option::as_ref)
                .and_then(|m| m.base_color_map.clone())
                .or_else(|| {
                    closure
                        .textures
                        .get(i)
                        .and_then(Option::as_ref)
                        .map(|t| t.name.clone())
                })
        })
        .collect()
}

/// All install files for `closure` as UT2004 character `name` (already
/// sanitized), keyed by path relative to the UT2004 folder. Skins found in
/// `stock` are referenced; the rest are imported from TGAs.
pub fn character_files(
    closure: &CharacterClosure,
    name: &str,
    animation: Option<&AnimationLink>,
    stock: &StockContent,
) -> Result<HashMap<PathBuf, Vec<u8>>> {
    character_files_with_team(closure, name, animation, stock, &[])
}

/// [`character_files`] plus team skins. Slots with team skins move to the
/// front (UT2004 team-colours only `Skins[0]`, and `Skins[1]` with
/// `TeamFace=1`); each gets `<skin>_0..3` imported beside it.
pub fn character_files_with_team(
    closure: &CharacterClosure,
    name: &str,
    animation: Option<&AnimationLink>,
    stock: &StockContent,
    team: &[SlotTeamSkins],
) -> Result<HashMap<PathBuf, Vec<u8>>> {
    // Both port paths start here before adding KarmaData/<name>.ka.
    check_package_name(name).map_err(crate::error::ParseError::Unsupported)?;
    let source_mesh = &closure.character.mesh;
    let mesh_name = format!("{name}Mesh");
    let mut files = HashMap::new();

    let names = slot_texture_names(closure);
    let slot_count = names.len();
    let team_of = |i: usize| team.iter().find(|t| t.slot == i);
    let mut all_slots = Vec::with_capacity(slot_count);
    for (i, named) in names.into_iter().enumerate() {
        let tex = closure
            .textures
            .get(i)
            .and_then(Option::as_ref)
            .or_else(|| team_of(i).and_then(|t| t.neutral.as_ref()));
        // A team-coloured slot is imported so its `_<team>` skins sit beside it;
        // the base keeps two characters of room for the `_N` suffix.
        if let (Some(t), Some(_)) = (tex, team_of(i)) {
            if let Some(tga) = encode_tga(t) {
                let mut n = import_name(&t.name);
                n.truncate(61);
                all_slots.push(SlotTexture::Imported(n, tga, TexAlpha::from_tex(t)));
                continue;
            }
        }
        all_slots.push(match (named, tex) {
            (Some(n), _) if stock.player_skins.contains(&n) => SlotTexture::Stock(n),
            (_, Some(t)) => match encode_tga(t) {
                Some(tga) => {
                    SlotTexture::Imported(import_name(&t.name), tga, TexAlpha::from_tex(t))
                }
                None => SlotTexture::None,
            },
            (Some(n), None) if !n.starts_with('<') => SlotTexture::Stock(n),
            _ => SlotTexture::None,
        });
    }

    // Keep only the slots a triangle uses, with the face texture second:
    // xPawn overwrites Skins[0] and Skins[1] with BodySkin and FaceSkin.
    let mut used = vec![0u32; slot_count];
    for s in &source_mesh.sections {
        if let Some(u) = used.get_mut(s.material_index.max(0) as usize) {
            *u += s.index_count / 3;
        }
    }
    let mut order: Vec<usize> = (0..slot_count).filter(|&i| used[i] > 0).collect();
    if let Some(face) = order
        .iter()
        .skip(1)
        .copied()
        .filter(|&i| all_slots[i].is_face())
        .max_by_key(|&i| used[i])
    {
        if !all_slots[order[0]].is_face() {
            order.retain(|&i| i != face);
            order.insert(1, face);
        }
    }
    // Team-coloured slots first; when more than two slots have team skins
    // (e.g. SkaarjLight Legs/Arms/Chest), put the highest-triangle-count slots
    // in 0 and 1 so stock BodySkin/FaceSkin cover the largest body surfaces.
    if order.iter().any(|&i| team_of(i).is_some()) {
        let (mut teamed, rest): (Vec<usize>, Vec<usize>) =
            order.iter().partition(|&&i| team_of(i).is_some());
        if teamed.len() > 2 {
            teamed.sort_by(|&a, &b| used[b].cmp(&used[a]));
        }
        teamed.extend(rest);
        order = teamed;
    }
    let mut mesh = source_mesh.clone();
    for s in &mut mesh.sections {
        s.material_index = order
            .iter()
            .position(|&o| o as i32 == s.material_index)
            .unwrap_or(0) as i32;
    }
    mesh.materials = order
        .iter()
        .map(|&o| source_mesh.materials.get(o).cloned().unwrap_or_default())
        .collect();
    let mut taken: Vec<Option<SlotTexture>> = all_slots.into_iter().map(Some).collect();
    let mut slots: Vec<SlotTexture> = order.iter().map(|&o| taken[o].take().unwrap()).collect();
    // Different pictures get different names; slots showing the same one keep
    // sharing it.
    let mut used_names = HashSet::new();
    let mut named: Vec<(String, String, usize)> = Vec::new();
    for pos in 0..slots.len() {
        let SlotTexture::Imported(base, tga, _) = &slots[pos] else {
            continue;
        };
        let team = team_of(order[pos]).map(|t| &t.teams);
        let shared = named.iter().find(|(raw, _, p)| {
            raw == base
                && matches!(&slots[*p], SlotTexture::Imported(_, other, _) if other == tga)
                && (team.is_none() || team == team_of(order[*p]).map(|t| &t.teams))
        });
        let name = match shared {
            Some((_, name, _)) => name.clone(),
            None => unique_import(base, team.is_some(), &mut used_names),
        };
        named.push((base.clone(), name.clone(), pos));
        if let SlotTexture::Imported(base, _, _) = &mut slots[pos] {
            *base = name;
        }
    }
    // `(final slot, base name, team (TGA, alpha))` for every team-coloured slot.
    // Slots 0 and 1 are swapped by stock `SpeciesType.SetTeamSkin`; slots >= 2
    // are swapped by the port's generated `*Species.ApplyExtraSkins` override.
    type TeamTgaList = Vec<(Vec<u8>, TexAlpha)>;
    let mut team_tgas: Vec<(usize, String, TeamTgaList)> = Vec::new();
    for (pos, &o) in order.iter().enumerate() {
        if let (Some(t), SlotTexture::Imported(base, _, base_alpha)) = (team_of(o), &slots[pos]) {
            let tgas: Option<TeamTgaList> = t
                .teams
                .iter()
                .map(|tt| encode_tga(tt).map(|b| (b, base_alpha.combine(TexAlpha::from_tex(tt)))))
                .collect();
            if let Some(tgas) = tgas {
                team_tgas.push((pos, base.clone(), tgas));
            }
        }
    }
    for (_, base, tgas) in &team_tgas {
        for (k, (tga, _)) in tgas.iter().enumerate() {
            files.insert(
                PathBuf::from(format!("{name}/Textures/{base}_{k}.tga")),
                tga.clone(),
            );
        }
    }

    for s in &slots {
        if let SlotTexture::Imported(t, tga, _) = s {
            files.insert(
                PathBuf::from(format!("{name}/Textures/{t}.tga")),
                tga.clone(),
            );
        }
    }
    let material_names: Vec<String> = slots
        .iter()
        .enumerate()
        .map(|(i, s)| match s {
            SlotTexture::Imported(n, _, _) | SlotTexture::Stock(n) => n.clone(),
            SlotTexture::None => format!("material_{i}"),
        })
        .collect();
    files.insert(
        PathBuf::from(format!("{name}/Models/{name}.psk")),
        export_psk(&mesh, &material_names)?,
    );
    let emit_psa = animation.is_none() && !closure.character.animations.is_empty();
    if emit_psa {
        files.insert(
            PathBuf::from(format!("{name}/Models/{name}.psa")),
            export_psa(&closure.character.skeleton, &closure.character.animations)?,
        );
    }

    // Import script.
    let mut uc = String::new();
    let _ = writeln!(
        uc,
        "// Generated by Unrealizer. Built by `ucc make` into System/{name}.u."
    );
    let _ = writeln!(uc, "class {name} extends Object;\n");
    if let Some(a) = animation {
        let _ = writeln!(uc, "#exec OBJ LOAD FILE=..\\Animations\\{}.ukx", a.package);
    }
    if slots.iter().any(|s| matches!(s, SlotTexture::Stock(_))) {
        let _ = writeln!(uc, "#exec OBJ LOAD FILE=..\\Textures\\PlayerSkins.utx");
    }
    let _ = writeln!(
        uc,
        "#exec MESH MODELIMPORT MESH={mesh_name} MODELFILE=Models\\{name}.psk LODSTYLE=10"
    );
    if let Some(placement) = mesh.legacy_placement.or_else(|| {
        (!emit_psa).then_some(crate::ir::mesh::LegacyMeshPlacement {
            origin: [0.0; 3],
            rotation: [0; 3],
            scale: [1.0; 3],
        })
    }) {
        let [ox, oy, oz] = placement.origin;
        let [pitch, yaw, roll] = placement.rotation;
        let _ = writeln!(
            uc,
            "#exec MESH ORIGIN MESH={mesh_name} X={ox} Y={oy} Z={oz} YAW={} PITCH={} ROLL={}",
            yaw >> 8,
            pitch >> 8,
            roll >> 8
        );
        let [sx, sy, sz] = placement.scale;
        let _ = writeln!(uc, "#exec MESH SCALE MESH={mesh_name} X={sx} Y={sy} Z={sz}");
    }
    if let Some(a) = animation {
        let _ = writeln!(
            uc,
            "#exec MESH DEFAULTANIM MESH={mesh_name} ANIM={}.{}",
            a.package, a.animation
        );
    } else if emit_psa {
        let anim_name = format!("{name}Anim");
        let _ = writeln!(
            uc,
            "#exec ANIM IMPORT ANIM={anim_name} ANIMFILE=Models\\{name}.psa COMPRESS=1 IMPORTSEQS=1"
        );
        let _ = writeln!(uc, "#exec ANIM DIGEST ANIM={anim_name} USERAWINFO VERBOSE");
        // Notifies (footsteps, sounds) go after DIGEST (ucc drops them before it).
        // IR times are seconds; `ANIM NOTIFY` takes 0..1 of the sequence.
        // The PSA writer extends short sequences to include late keys.
        let psa = crate::assets::psk::inspect_psa(
            &files[&PathBuf::from(format!("{name}/Models/{name}.psa"))],
        )?;
        for (seq, (_, frames, rate)) in closure.character.animations.iter().zip(psa.sequences) {
            let dur = frames as f32 / rate;
            for n in &seq.notifies {
                if dur <= 0.0 || n.function.is_empty() || n.function.contains(char::is_whitespace) {
                    continue;
                }
                let _ = writeln!(
                    uc,
                    "#exec ANIM NOTIFY ANIM={anim_name} SEQ={} TIME={:.4} FUNCTION={}",
                    seq.name,
                    (n.time / dur).clamp(0.0, 1.0),
                    n.function
                );
            }
        }
        let _ = writeln!(
            uc,
            "#exec MESH DEFAULTANIM MESH={mesh_name} ANIM={anim_name}"
        );
    }
    // DXT-compress like the stock skins: DXT5 only when the material actually
    // uses alpha (`bAlphaTexture` or `bMasked`); opaque skins always use DXT1
    // even if the source TGA carries an unused specular mask in alpha.
    let import_line = |uc: &mut String, t: &str, alpha: TexAlpha| {
        let dxt = alpha.dxt_flags();
        let _ = writeln!(
            uc,
            "#exec TEXTURE IMPORT NAME={t} FILE=Textures\\{t}.tga GROUP=Skins MIPS=ON {dxt}"
        );
    };
    let mut imported_team_bases: HashSet<String> = HashSet::new();
    for (_, base, tgas) in &team_tgas {
        if !imported_team_bases.insert(base.to_ascii_lowercase()) {
            continue;
        }
        for (k, (_, alpha)) in tgas.iter().enumerate() {
            import_line(&mut uc, &format!("{base}_{k}"), *alpha);
        }
    }
    for (i, s) in slots.iter().enumerate() {
        let texture = match s {
            SlotTexture::Imported(t, _, alpha) => {
                import_line(&mut uc, t, *alpha);
                t.clone()
            }
            SlotTexture::Stock(t) => format!("PlayerSkins.{t}"),
            SlotTexture::None => continue,
        };
        let _ = writeln!(
            uc,
            "#exec MESHMAP SETTEXTURE MESHMAP={mesh_name} NUM={i} TEXTURE={texture}"
        );
    }
    files.insert(
        PathBuf::from(format!("{name}/Classes/{name}.uc")),
        uc.into_bytes(),
    );

    // Player record. Skins[0]/[1] come from BodySkin/FaceSkin; the other
    // slots keep the defaults the import script set.
    let skin_ref = |i: usize| match slots.get(i) {
        // Imported skins sit in the `Skins` group (`GROUP=Skins` above).
        Some(SlotTexture::Imported(t, _, _)) => Some(format!("{name}.Skins.{t}")),
        Some(SlotTexture::Stock(t)) => Some(format!("PlayerSkins.{t}")),
        _ => None,
    };
    let female = [&closure.character.name, &mesh.name]
        .into_iter()
        .chain(material_names.first())
        .any(|n| n.contains("Female"));
    let sex = if female { "Female" } else { "Male" };
    let species = stock.species.as_deref().unwrap_or("xGame.SPECIES_Human");
    let class = species.rsplit('.').next().unwrap_or(species);
    let race = match class.to_ascii_lowercase().as_str() {
        "species_egypt" => "Egyptian",
        "species_alien" => "Gen Mo'Kai",
        "species_jugg" => "Juggernaut",
        "species_merc" => "Mercenary",
        "species_night" => "Nightmare",
        "species_bot" => "Robot",
        "species_skaarj" => "Skaarj",
        _ => "Human",
    };
    let mut player = format!(
        "Player=(DefaultName=\"{name}\",Mesh={name}.{mesh_name},Species={species},Sex={sex},Race=\"{race}\",BotUse=3"
    );
    // xUtil rejects a record without both skins, so a slot with no texture of
    // its own (or a one-material mesh, e.g. a UT3 MasterMesh) borrows the other.
    let body = skin_ref(0).or_else(|| skin_ref(1));
    let face = skin_ref(1).or_else(|| body.clone());
    if let (Some(b), Some(f)) = (body, face) {
        let _ = write!(player, ",BodySkin={b},FaceSkin={f}");
    }
    if let Some(p) = &stock.portrait {
        let _ = write!(player, ",Portrait={p}");
    }
    if team_tgas.iter().any(|(pos, _, _)| *pos == 1) {
        player.push_str(",TeamFace=1");
    }
    player.push_str(",Menu=\"\")");
    files.insert(
        PathBuf::from(format!("System/{name}.upl")),
        format!("[Public]\r\n{player}\r\n").into_bytes(),
    );
    Ok(files)
}

/// Steps after the static mesh files are in place.
pub fn static_mesh_build_steps(name: &str, mesh: &str) -> Vec<String> {
    vec![
        format!(
            "In System/UT2004.ini, under [Editor.EditorEngine], add EditPackages={name} after the last EditPackages= line"
        ),
        format!("Retail 3369 UCC rejects ASE, so use the OldUnreal 3374 patch: from the System folder run `ucc make` (Windows) or `./ucc-bin make` (Linux); it builds System/{name}.u"),
        format!("In UnrealEd, open {name}.u in the Static Mesh browser and place {name}.{mesh}"),
    ]
}

/// All install files for static mesh `closure` in UT2004 package `name`
/// (already sanitized), keyed by path relative to the UT2004 folder: the
/// mesh as ASE, its textures as TGA, and the `#exec` script `ucc make`
/// imports them with. Simple collision shapes become `MCDCX_` convex hull
/// objects in the ASE; without them UT2004 collides with the render
/// triangles.
pub fn static_mesh_files(
    closure: &crate::convert::map::StaticMeshClosure,
    name: &str,
) -> HashMap<PathBuf, Vec<u8>> {
    let mesh = &closure.mesh;
    let mesh_name = super::sanitize_name(&mesh.name);
    let mut files = HashMap::new();
    let mut uc = String::new();
    let _ = writeln!(
        uc,
        "// Generated by Unrealizer. Built by `ucc make` into System/{name}.u."
    );
    let _ = writeln!(
        uc,
        "class {name} extends Object;
"
    );
    let mut material_names = Vec::new();
    let mut imports = PictureImports::default();
    for i in 0..mesh.materials.len().max(1) {
        match closure.textures.get(i).and_then(Option::as_ref) {
            Some(t) => {
                let tga = encode_tga(t);
                let (tex, is_new) = imports.name(&t.name, tga.as_deref());
                if let Some(tga) = tga.filter(|_| is_new) {
                    files.insert(PathBuf::from(format!("{name}/Textures/{tex}.tga")), tga);
                    let _ = writeln!(
                        uc,
                        "#exec TEXTURE IMPORT NAME={tex} FILE=Textures\\{tex}.tga GROUP=Skins MIPS=ON"
                    );
                }
                material_names.push(tex);
            }
            None => material_names.push(format!("material_{i}")),
        }
    }
    files.insert(
        PathBuf::from(format!("{name}/Models/{mesh_name}.ase")),
        crate::export::ase::export_ase(
            mesh,
            &material_names,
            &crate::convert::map::collision_meshes(closure, &format!("MCDCX_{mesh_name}")),
        )
        .into_bytes(),
    );
    let _ = writeln!(
        uc,
        "#exec STATICMESH IMPORT NAME={mesh_name} FILE=Models\\{mesh_name}.ase COLLISION=0"
    );
    files.insert(
        PathBuf::from(format!("{name}/Classes/{name}.uc")),
        uc.into_bytes(),
    );
    files
}

/// All install files for a mixed weapon as UT2004 package `name` (sanitized),
/// keyed by path relative to the UT2004 folder.
pub fn weapon_files(weapon: &MixedWeapon, name: &str) -> Result<HashMap<PathBuf, Vec<u8>>> {
    check_package_name(name).map_err(crate::error::ParseError::Unsupported)?;
    let closure = &weapon.closure;
    let mesh = &closure.character.mesh;
    let mesh_name = format!("{name}Mesh");
    let mut files = HashMap::new();

    let mut material_names = Vec::new();
    let mut tga_imports = Vec::new();
    let slot_count = mesh.materials.len().max(closure.textures.len()).max(1);
    let anim_name = format!("{name}Anim");
    let mut imports = PictureImports {
        used: HashSet::from([name, &mesh_name, &anim_name].map(str::to_ascii_lowercase)),
        ..Default::default()
    };
    // An empty slot keeps its placeholder name, so no picture may take it.
    imports.used.extend(
        (0..slot_count)
            .filter(|&i| closure.textures.get(i).and_then(Option::as_ref).is_none())
            .map(|i| format!("material_{i}")),
    );
    let mut encoded_tex = HashSet::new();
    // Which slots show an imported picture.
    let mut textured = Vec::with_capacity(slot_count);
    for i in 0..slot_count {
        if let Some(tex) = closure.textures.get(i).and_then(Option::as_ref) {
            let tga = encode_tga(tex);
            let (clean, is_new) = imports.name(&tex.name, tga.as_deref());
            if let Some(tga) = tga.filter(|_| is_new) {
                let pot = tex
                    .base()
                    .is_some_and(|m| m.width.is_power_of_two() && m.height.is_power_of_two());
                files.insert(PathBuf::from(format!("{name}/Textures/{clean}.tga")), tga);
                encoded_tex.insert(clean.clone());
                let tex_flags = match (pot, TexAlpha::from_tex(tex)) {
                    // Drawn alpha-blended (bAlphaTexture), like UE2 glass.
                    (false, TexAlpha::Alpha) => "MIPS=OFF ALPHA=1",
                    (false, TexAlpha::Masked) => "MIPS=OFF FLAGS=2",
                    (false, TexAlpha::Opaque) => "MIPS=OFF",
                    (true, TexAlpha::Alpha) => "MIPS=ON DXT=5 ALPHA=1",
                    (true, TexAlpha::Masked) => "MIPS=ON DXT=5 FLAGS=2",
                    (true, TexAlpha::Opaque) => "MIPS=ON DXT=1 ALPHA=0",
                };
                tga_imports.push(format!(
                    "#exec TEXTURE IMPORT NAME={clean} FILE=Textures\\{clean}.tga GROUP=Skins {tex_flags}"
                ));
            }
            textured.push(encoded_tex.contains(&clean));
            material_names.push(clean);
        } else {
            textured.push(false);
            material_names.push(format!("material_{i}"));
        }
    }

    files.insert(
        PathBuf::from(format!("{name}/Models/{name}.psk")),
        export_psk(mesh, &material_names)?,
    );
    let emit_psa = !closure.character.animations.is_empty();
    if emit_psa {
        files.insert(
            PathBuf::from(format!("{name}/Models/{name}.psa")),
            export_psa(&closure.character.skeleton, &closure.character.animations)?,
        );
    }

    let mut uc = String::new();
    let _ = writeln!(
        uc,
        "// Generated by Unrealizer. Built by `ucc make` into System/{name}.u."
    );
    let _ = writeln!(uc, "class {name} extends Weapon;\n");
    for line in &tga_imports {
        let _ = writeln!(uc, "{line}");
    }
    let _ = writeln!(
        uc,
        "#exec MESH MODELIMPORT MESH={mesh_name} MODELFILE=Models\\{name}.psk LODSTYLE=10"
    );
    if let Some(placement) = mesh.legacy_placement {
        let [ox, oy, oz] = placement.origin;
        let [pitch, yaw, roll] = placement.rotation;
        let _ = writeln!(
            uc,
            "#exec MESH ORIGIN MESH={mesh_name} X={ox} Y={oy} Z={oz} YAW={} PITCH={} ROLL={}",
            yaw >> 8,
            pitch >> 8,
            roll >> 8
        );
        let [sx, sy, sz] = placement.scale;
        let _ = writeln!(uc, "#exec MESH SCALE MESH={mesh_name} X={sx} Y={sy} Z={sz}");
    }
    if emit_psa {
        let _ = writeln!(
            uc,
            "#exec ANIM IMPORT ANIM={anim_name} ANIMFILE=Models\\{name}.psa COMPRESS=1 IMPORTSEQS=1"
        );
        let _ = writeln!(uc, "#exec ANIM DIGEST ANIM={anim_name} USERAWINFO VERBOSE");
        let _ = writeln!(
            uc,
            "#exec MESH DEFAULTANIM MESH={mesh_name} ANIM={anim_name}"
        );
    }
    for (i, mat) in material_names.iter().enumerate() {
        if textured[i] {
            let _ = writeln!(
                uc,
                "#exec MESHMAP SETTEXTURE MESHMAP={mesh_name} NUM={i} TEXTURE={mat}"
            );
        }
    }

    let primary = weapon
        .fire_modes
        .iter()
        .find(|m| m.mode.eq_ignore_ascii_case("primary"))
        .or_else(|| weapon.fire_modes.first());
    let alt = weapon
        .fire_modes
        .iter()
        .find(|m| m.mode.eq_ignore_ascii_case("alt"))
        .or_else(|| weapon.fire_modes.get(1));

    let mut write_fire = |class: &str, mode: Option<&MixedFireMode>| {
        let mut projectile = "XWeapons.RocketProj".to_string();
        if let Some(mode) = mode.filter(|m| !m.instant_hit) {
            let mut defaults = String::new();
            for (key, field) in PROJECTILE_PROPERTIES {
                // Size numbers describe the donor's mesh, not the stock rocket.
                if matches!(key, "draw_scale" | "collision_radius") {
                    continue;
                }
                let mut value = mode.properties.get(key).copied();
                // The engine caps flight at MaxSpeed, so it must not be
                // below the chosen speed.
                if key == "max_speed" {
                    if let Some(&speed) = mode.properties.get("speed") {
                        value = Some(value.map_or(speed, |v| v.max(speed)));
                    }
                }
                if let Some(value) = value.filter(|v| v.is_finite()) {
                    let _ = writeln!(defaults, "    {field}={value}");
                }
            }
            if !defaults.is_empty() {
                let subclass = format!("{class}Proj");
                let source = format!(
                    "class {subclass} extends RocketProj;\n\ndefaultproperties\n{{\n{defaults}}}\n"
                );
                files.insert(
                    PathBuf::from(format!("{name}/Classes/{subclass}.uc")),
                    source.into_bytes(),
                );
                projectile = format!("{name}.{subclass}");
            }
        }
        files.insert(
            PathBuf::from(format!("{name}/Classes/{class}.uc")),
            weapon_fire_uc(class, mode, &projectile).into_bytes(),
        );
    };
    let fire_class = format!("{name}Fire");
    write_fire(&fire_class, primary);
    let alt_fire_class = match alt {
        Some(alt_mode) => {
            let cls = format!("{name}AltFire");
            write_fire(&cls, Some(alt_mode));
            cls
        }
        None => fire_class.clone(),
    };

    let pickup_class = format!("{name}Pickup");
    let pickup_uc = format!(
        "class {pickup_class} extends UTWeaponPickup;\n\n\
         defaultproperties\n{{\n    \
         InventoryType=class'{name}.{name}'\n    \
         PickupMessage=\"You got the {name}.\"\n    \
         StaticMesh=StaticMesh'WeaponStaticMesh.ShockRiflePickup'\n\
         }}\n"
    );
    files.insert(
        PathBuf::from(format!("{name}/Classes/{pickup_class}.uc")),
        pickup_uc.into_bytes(),
    );

    let safe_item_name: String = weapon
        .name
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != '\\')
        .collect();
    let _ = writeln!(uc, "\ndefaultproperties\n{{");
    let _ = writeln!(uc, "    ItemName=\"{safe_item_name}\"");
    let _ = writeln!(uc, "    Mesh=SkeletalMesh'{name}.{mesh_name}'");
    let _ = writeln!(uc, "    AttachmentClass=class'XWeapons.ShockAttachment'");
    let _ = writeln!(uc, "    FireModeClass(0)=class'{name}.{fire_class}'");
    let _ = writeln!(uc, "    FireModeClass(1)=class'{name}.{alt_fire_class}'");
    let _ = writeln!(uc, "    PickupClass=class'{name}.{pickup_class}'");
    let _ = writeln!(uc, "}}");

    files.insert(
        PathBuf::from(format!("{name}/Classes/{name}.uc")),
        uc.into_bytes(),
    );
    Ok(files)
}

fn weapon_fire_uc(class_name: &str, mode: Option<&MixedFireMode>, projectile: &str) -> String {
    let fire_rate = mode
        .and_then(|m| m.properties.get("fire_rate").copied())
        .filter(|&v| v > 0.0 && v.is_finite())
        .unwrap_or(0.5);
    let damage = mode
        .and_then(|m| m.properties.get("damage").copied())
        .filter(|&v| v > 0.0 && v.is_finite())
        .unwrap_or(35.0);
    let proj_fire = mode.is_some_and(|m| !m.instant_hit);
    if proj_fire {
        let ammo = mode
            .and_then(|m| m.properties.get("ammo_per_fire"))
            .map(|n| format!("AmmoPerFire={}\n    ", n.round() as i32))
            .unwrap_or_default();
        format!(
            "class {class_name} extends ProjectileFire;\n\n\
             defaultproperties\n{{\n    \
             FireRate={fire_rate:.3}\n    \
             {ammo}ProjectileClass=class'{projectile}'\n    \
             AmmoClass=class'XWeapons.RocketAmmo'\n\
             }}\n"
        )
    } else {
        let dmg = damage.round() as i32;
        format!(
            "class {class_name} extends InstantFire;\n\n\
             defaultproperties\n{{\n    \
             FireRate={fire_rate:.3}\n    \
             DamageMin={dmg}\n    \
             DamageMax={dmg}\n    \
             AmmoClass=class'XWeapons.ShockAmmo'\n\
             }}\n"
        )
    }
}

/// Patch `ucc make`'s multi-material `SkeletalMesh` zeroed `FMeshMaterial.TextureIndex`
/// bug (restoring `0..N-1` slot indices inside a compiled `.u` package).
/// Returns the number of skeletal-mesh exports patched.
pub fn patch_compiled_skeletal_mesh_material_indices(u_bytes: &mut [u8]) -> Result<usize> {
    let pkg = Package::parse(u_bytes)?;
    let mut per_export: Vec<Vec<(usize, i32)>> = Vec::new();
    for export in &pkg.exports {
        if !crate::assets::common::export_class_name(&pkg, export)
            .eq_ignore_ascii_case("SkeletalMesh")
        {
            continue;
        }
        let Ok((tex_count, mats)) =
            crate::assets::ue2::skeletal_mesh_material_offsets(&pkg, export, u_bytes)
        else {
            continue;
        };
        if mats.len() >= 2 && tex_count >= 2 && mats.iter().all(|&(_, _, idx)| idx == 0) {
            let edits: Vec<(usize, i32)> = mats
                .iter()
                .take(tex_count)
                .enumerate()
                .map(|(slot, &(offset, _, _))| (offset, slot as i32))
                .collect();
            if !edits.is_empty() {
                per_export.push(edits);
            }
        }
    }
    let mut patched_exports = 0usize;
    for edits in per_export {
        let mut any_written = false;
        for (offset, idx) in edits {
            if let Some(slice) = u_bytes.get_mut(offset..offset + 4) {
                slice.copy_from_slice(&idx.to_le_bytes());
                any_written = true;
            }
        }
        if any_written {
            patched_exports += 1;
        }
    }
    Ok(patched_exports)
}

/// Outcome of compiling a UT2004 mod package via `ucc make` and patching
/// multi-material `TextureIndex` entries.
#[derive(Debug, Clone)]
pub struct Ut2004CompileOutcome {
    pub command: String,
    pub output: PathBuf,
    pub log: String,
    pub diagnostics: Vec<Diagnostic>,
    pub success: bool,
    pub patched_meshes: usize,
}

/// Register `package` in `UT2004.ini`, invoke `ucc make`, and patch compiled
/// multi-material skeletal-mesh `TextureIndex` slots.
pub fn compile_package(
    install: &super::GameInstall,
    package: &str,
) -> Result<Ut2004CompileOutcome> {
    let plan = plan_compile(install, package).map_err(crate::error::ParseError::Unsupported)?;
    if !plan.can_run() {
        return Err(crate::error::ParseError::Unsupported(
            plan.problems.join("; "),
        ));
    }
    let entry_uc = plan.classes_dir.join(format!("{package}.uc"));
    if !entry_uc.is_file() {
        return Err(crate::error::ParseError::Unsupported(format!(
            "missing {} — run Install before compiling",
            entry_uc.display()
        )));
    }
    if plan.output.is_file() {
        let head = std::fs::read_to_string(&entry_uc).unwrap_or_default();
        if !head.starts_with("// Generated by Unrealizer.") {
            return Err(crate::error::ParseError::Unsupported(format!(
                "refusing to overwrite existing {} because {} was not generated by Unrealizer",
                plan.output.display(),
                entry_uc.display()
            )));
        }
    }
    let mut patched_meshes = 0usize;
    let res = run_registered_with(&plan, || {
        let mut bytes = std::fs::read(&plan.output)?;
        patched_meshes = patch_compiled_skeletal_mesh_material_indices(&mut bytes)
            .map_err(std::io::Error::other)?;
        if patched_meshes > 0 {
            crate::files::write_atomic(&plan.output, &bytes)?;
        }
        Ok(())
    })?;
    Ok(Ut2004CompileOutcome {
        command: plan.command_line(),
        output: plan.output,
        log: res.log,
        diagnostics: res.diagnostics,
        success: res.success,
        patched_meshes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::closure::CharacterSource;
    use crate::ir::material::IrMaterial;
    use crate::ir::mesh::LegacyMeshPlacement;
    use crate::ir::{
        IrBone, IrCharacter, IrInfluence, IrMeshMaterial, IrMeshSection, IrTextureMip, IrVertex,
    };

    fn closure() -> CharacterClosure {
        let mut ch = IrCharacter::new("MercFemaleB");
        ch.skeleton.add_bone(IrBone::new("Bip01", -1));
        for p in [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            let mut v = IrVertex::new(p, [0.0, 0.0]);
            v.influences.push(IrInfluence {
                bone: 0,
                weight: 1.0,
            });
            ch.mesh.add_vertex(v);
        }
        // Slot 0 (Merc body) and slot 2 (Egypt head) are used; slot 1
        // (Merc's replaced head) is not.
        ch.mesh.indices = vec![0, 1, 2, 2, 1, 0];
        ch.mesh.sections = vec![
            IrMeshSection {
                material_index: 0,
                first_index: 0,
                index_count: 3,
            },
            IrMeshSection {
                material_index: 2,
                first_index: 3,
                index_count: 3,
            },
        ];
        ch.mesh.materials = vec![IrMeshMaterial::default(); 3];
        ch.mesh.legacy_placement = Some(LegacyMeshPlacement {
            origin: [0.0, 0.0, 105.0],
            rotation: [0, -16384, 0],
            scale: [0.44; 3],
        });
        ch.sync_mesh_skeleton();
        let mut c = CharacterClosure::new(
            CharacterSource::Mixed {
                name: "NightMerc".into(),
                sources: vec![],
            },
            ch,
        );
        let mut body = IrMaterial::new("slot_0");
        body.base_color_map = Some("MercFemaleBBodyA".into());
        let mut merc_head = IrMaterial::new("slot_1");
        merc_head.base_color_map = Some("MercFemaleBHeadA".into());
        c.materials = vec![Some(body), Some(merc_head), Some(IrMaterial::new("slot_2"))];
        let mut face = IrTexture::new("EgyptFemaleAHeadA");
        face.push_mip(IrTextureMip::new(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]).unwrap())
            .unwrap();
        c.textures = vec![None, None, Some(face)];
        c
    }

    #[test]
    fn writes_script_psk_skins_and_player_record() {
        let anim = AnimationLink {
            package: "HumanFemaleA".into(),
            animation: "BipedFemaleA".into(),
        };
        let stock = StockContent {
            player_skins: HashSet::new(),
            portrait: Some("PlayerPictures.cEgyptFemaleA".into()),
            species: Some("xGame.SPECIES_Merc".into()),
        };
        let files = character_files(&closure(), "NightMerc", Some(&anim), &stock).unwrap();
        let mut paths: Vec<String> = files.keys().map(|p| p.display().to_string()).collect();
        paths.sort();
        assert_eq!(
            paths,
            [
                "NightMerc/Classes/NightMerc.uc",
                "NightMerc/Models/NightMerc.psk",
                "NightMerc/Textures/EgyptFemaleAHeadA.tga",
                "System/NightMerc.upl",
            ]
        );
        let uc = String::from_utf8(files[&PathBuf::from("NightMerc/Classes/NightMerc.uc")].clone())
            .unwrap();
        for line in [
            "class NightMerc extends Object;",
            "#exec OBJ LOAD FILE=..\\Animations\\HumanFemaleA.ukx",
            "#exec OBJ LOAD FILE=..\\Textures\\PlayerSkins.utx",
            "#exec MESH MODELIMPORT MESH=NightMercMesh MODELFILE=Models\\NightMerc.psk LODSTYLE=10",
            "#exec MESH ORIGIN MESH=NightMercMesh X=0 Y=0 Z=105 YAW=-64 PITCH=0 ROLL=0",
            "#exec MESH SCALE MESH=NightMercMesh X=0.44 Y=0.44 Z=0.44",
            "#exec MESH DEFAULTANIM MESH=NightMercMesh ANIM=HumanFemaleA.BipedFemaleA",
            "#exec MESHMAP SETTEXTURE MESHMAP=NightMercMesh NUM=0 TEXTURE=PlayerSkins.MercFemaleBBodyA",
            "#exec TEXTURE IMPORT NAME=EgyptFemaleAHeadA FILE=Textures\\EgyptFemaleAHeadA.tga GROUP=Skins MIPS=ON DXT=1 ALPHA=0",
            "#exec MESHMAP SETTEXTURE MESHMAP=NightMercMesh NUM=1 TEXTURE=EgyptFemaleAHeadA",
        ] {
            assert!(uc.contains(line), "missing `{line}` in\n{uc}");
        }
        let upl = String::from_utf8(files[&PathBuf::from("System/NightMerc.upl")].clone()).unwrap();
        assert!(upl.starts_with(
            "[Public]\r\nPlayer=(DefaultName=\"NightMerc\",Mesh=NightMerc.NightMercMesh,"
        ));
        assert!(upl.contains(
            "BodySkin=PlayerSkins.MercFemaleBBodyA,FaceSkin=NightMerc.Skins.EgyptFemaleAHeadA"
        ));
        assert!(upl.contains("Sex=Female"));
        assert!(upl.contains(",Portrait=PlayerPictures.cEgyptFemaleA,"));
        assert!(upl.contains(",Species=xGame.SPECIES_Merc,"));
        assert!(upl.contains(",Race=\"Mercenary\",BotUse=3,"));
        assert!(
            !uc.contains("MercFemaleBHeadA"),
            "unused slot dropped:\n{uc}"
        );
        // TGA: 2x1, BGRA, bottom-up.
        let tga = &files[&PathBuf::from("NightMerc/Textures/EgyptFemaleAHeadA.tga")];
        assert_eq!(tga.len(), 18 + 8);
        assert_eq!(&tga[18..22], &[3, 2, 1, 4]);
    }

    #[test]
    fn player_record_matches_exact_species_class_names() {
        for (species, race) in [
            ("xGame.SPECIES_Egypt", "Egyptian"),
            ("xGame.SPECIES_Alien", "Gen Mo'Kai"),
            ("xGame.SPECIES_Jugg", "Juggernaut"),
            ("xGame.SPECIES_Merc", "Mercenary"),
            ("xGame.SPECIES_Night", "Nightmare"),
            ("species_BOT", "Robot"),
            ("xGame.SPECIES_Skaarj", "Skaarj"),
            ("xGame.SPECIES_Human", "Human"),
            ("SkaarjPack.CustomSpecies", "Human"),
            ("MyMod.SPECIES_SkaarjHybrid", "Human"),
            ("MyMod.CustomSPECIES_Bot", "Human"),
        ] {
            let stock = StockContent {
                species: Some(species.into()),
                ..Default::default()
            };
            let files = character_files(&closure(), "Hero", None, &stock).unwrap();
            let upl = String::from_utf8_lossy(&files[Path::new("System/Hero.upl")]);
            assert!(
                upl.contains(&format!(",Race=\"{race}\",BotUse=3,")),
                "{upl}"
            );
        }
    }

    #[test]
    fn colliding_skin_names_keep_both_textures() {
        let mut c = closure();
        let mut body = c.textures[2].clone().unwrap();
        body.name = "Armor.A".into();
        body.mips[0].pixels[0] = 99;
        c.textures[0] = Some(body);
        c.textures[2].as_mut().unwrap().name = "Armor_A".into();
        let files = character_files(&c, "Hero", None, &StockContent::default()).unwrap();
        assert_ne!(
            files[Path::new("Hero/Textures/Armor_A.tga")],
            files[Path::new("Hero/Textures/Armor_A_1.tga")]
        );
        let psk =
            crate::assets::psk::inspect_psk(&files[Path::new("Hero/Models/Hero.psk")]).unwrap();
        assert_eq!(psk.materials, ["Armor_A", "Armor_A_1"]);
        let upl = String::from_utf8_lossy(&files[Path::new("System/Hero.upl")]);
        assert!(upl.contains("BodySkin=Hero.Skins.Armor_A,FaceSkin=Hero.Skins.Armor_A_1"));
        let mut used = HashSet::new();
        assert_eq!(unique_import("Armor", true, &mut used), "Armor");
        assert_ne!(unique_import("armor_0", false, &mut used), "armor_0");
    }

    #[test]
    fn weapon_texture_names_survive_psk_and_case_folding() {
        let mut c = closure();
        let tex = c.textures[2].clone().unwrap();
        let long = "a".repeat(63);
        c.textures = [
            format!("{long}a"),
            format!("{long}b"),
            "Glow".into(),
            "glow".into(),
        ]
        .into_iter()
        .map(|name| {
            Some(IrTexture {
                name,
                ..tex.clone()
            })
        })
        .collect();
        c.character
            .mesh
            .materials
            .resize(4, IrMeshMaterial::default());
        let weapon = MixedWeapon {
            name: "Gun".into(),
            closure: c,
            parts: Default::default(),
            sockets: vec![],
            fire_modes: vec![],
        };
        let files = weapon_files(&weapon, "Gun").unwrap();
        let psk = crate::assets::psk::inspect_psk(&files[Path::new("Gun/Models/Gun.psk")]).unwrap();
        let uc = String::from_utf8_lossy(&files[Path::new("Gun/Classes/Gun.uc")]);
        let mut used = HashSet::new();
        assert_eq!(psk.materials.len(), 4);
        for name in psk.materials {
            assert!(name.len() <= 63 && used.insert(name.to_ascii_lowercase()));
            assert!(files.contains_key(&PathBuf::from(format!("Gun/Textures/{name}.tga"))));
            assert!(uc.contains(&format!("TEXTURE IMPORT NAME={name} ")));
        }
    }

    #[test]
    fn same_named_pictures_get_their_own_import() {
        let red = {
            let mut t = IrTexture::new("Skin");
            t.push_mip(IrTextureMip::new(2, 1, vec![255, 0, 0, 255, 255, 0, 0, 255]).unwrap())
                .unwrap();
            t
        };
        let mut blue = red.clone();
        blue.mips[0].pixels = vec![0, 0, 255, 255, 0, 0, 255, 255];
        let textures = vec![Some(red.clone()), Some(blue.clone()), Some(red.clone())];

        let mut c = closure();
        c.textures = textures.clone();
        let weapon = MixedWeapon {
            name: "Gun".into(),
            closure: c,
            parts: Default::default(),
            sockets: vec![],
            fire_modes: vec![],
        };
        let gun = weapon_files(&weapon, "Gun").unwrap();
        let slots = crate::assets::psk::inspect_psk(&gun[Path::new("Gun/Models/Gun.psk")])
            .unwrap()
            .materials;
        assert_eq!(slots, ["Skin", "Skin_1", "Skin"]);

        let mut mesh = weapon.closure.character.mesh.clone();
        mesh.name = "Crate".into();
        let crates = static_mesh_files(
            &crate::convert::map::StaticMeshClosure {
                mesh,
                materials: vec![None; 3],
                textures,
                texture_status: vec![],
                collision: vec![],
                normal_textures: vec![],
                emissive_textures: vec![],
                hulls: vec![],
            },
            "CratePkg",
        );

        for (files, package) in [(&gun, "Gun"), (&crates, "CratePkg")] {
            for (name, texture) in [("Skin", &red), ("Skin_1", &blue)] {
                assert_eq!(
                    files[&PathBuf::from(format!("{package}/Textures/{name}.tga"))],
                    encode_tga(texture).unwrap()
                );
                let uc = &files[&PathBuf::from(format!("{package}/Classes/{package}.uc"))];
                assert_eq!(
                    String::from_utf8_lossy(uc)
                        .matches(&format!("TEXTURE IMPORT NAME={name} "))
                        .count(),
                    1
                );
            }
        }
    }

    #[test]
    fn missing_second_skin_borrows_the_body_skin() {
        let mut c = closure();
        c.textures[2] = None;
        let files = character_files(&c, "Hero", None, &StockContent::default()).unwrap();
        let upl = String::from_utf8_lossy(&files[Path::new("System/Hero.upl")]);
        let body = upl.split("BodySkin=").nth(1).unwrap();
        let body = body.split(',').next().unwrap();
        assert!(upl.contains(&format!("FaceSkin={body},")), "{upl}");
    }

    #[test]
    fn slots_with_one_picture_share_one_import() {
        let mut c = closure();
        c.textures[0] = c.textures[2].clone();
        let files = character_files(&c, "Hero", None, &StockContent::default()).unwrap();
        let tgas = files
            .keys()
            .filter(|p| p.extension().is_some_and(|e| e == "tga"))
            .count();
        assert_eq!(tgas, 1);
    }

    #[test]
    fn notifies_use_exported_psa_duration() {
        use crate::ir::{IrAnimNotify, IrAnimSequence, IrBoneTrack};
        let mut c = closure();
        let mut seq = IrAnimSequence::new("Walk");
        seq.num_frames = 5;
        seq.rate = 10.0;
        seq.tracks.push(IrBoneTrack {
            bone: 0,
            times: vec![0.0, 0.9],
            translations: vec![[0.0; 3]; 2],
            rotations: vec![[0.0, 0.0, 0.0, 1.0]; 2],
            scales: vec![],
        });
        seq.notifies.push(IrAnimNotify {
            time: 0.5,
            function: "Step".into(),
        });
        c.character.animations.push(seq);
        let files = character_files(&c, "Hero", None, &StockContent::default()).unwrap();
        let psa =
            crate::assets::psk::inspect_psa(&files[Path::new("Hero/Models/Hero.psa")]).unwrap();
        assert_eq!(psa.sequences[0].1, 10);
        let uc = String::from_utf8_lossy(&files[Path::new("Hero/Classes/Hero.uc")]);
        assert!(uc.contains("SEQ=Walk TIME=0.5000 FUNCTION=Step"));
    }

    #[test]
    fn imported_skin_names_fit_ue2_names() {
        let long = "T_CH_Krall_MHead01_D01_V01_SK1__MI_CH_Krall_MHead01_V01__opacity";
        assert_eq!(long.len(), 64);
        assert_eq!(import_name(long), &long[..63]);
        assert_eq!(import_name("Egypt Head.A"), "Egypt_Head_A");
    }

    #[test]
    fn static_mesh_files_import_textures_then_the_ase() {
        use crate::convert::map::StaticMeshClosure;
        let c = closure();
        let mut mesh = c.character.mesh.clone();
        mesh.name = "S_Crate".into();
        for v in &mut mesh.vertices {
            v.influences.clear();
        }
        let sm = StaticMeshClosure {
            mesh,
            materials: c.materials.clone(),
            textures: c.textures.clone(),
            texture_status: Vec::new(),
            collision: Vec::new(),
            normal_textures: Vec::new(),
            emissive_textures: Vec::new(),
            hulls: vec![crate::assets::ue3::static_mesh::ConvexHull {
                vertices: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                triangles: vec![[0, 1, 2], [0, 3, 1], [0, 2, 3], [1, 3, 2]],
            }],
        };
        let files = static_mesh_files(&sm, "S_CratePkg");
        let uc =
            String::from_utf8(files[&PathBuf::from("S_CratePkg/Classes/S_CratePkg.uc")].clone())
                .unwrap();
        let tex = uc
            .find(
                "#exec TEXTURE IMPORT NAME=EgyptFemaleAHeadA FILE=Textures\\EgyptFemaleAHeadA.tga",
            )
            .unwrap();
        let mesh = uc
            .find("#exec STATICMESH IMPORT NAME=S_Crate FILE=Models\\S_Crate.ase")
            .unwrap();
        assert!(tex < mesh, "textures must exist before the mesh import");
        let ase = String::from_utf8(files[&PathBuf::from("S_CratePkg/Models/S_Crate.ase")].clone())
            .unwrap();
        assert!(ase.contains("*SUBMATERIAL 0 {\n\t\t\t*MATERIAL_NAME \"material_0\""));
        assert!(ase.contains("*MATERIAL_NAME \"EgyptFemaleAHeadA\""));
        assert!(ase.contains("*MESH_MTLID 2"));
        assert!(ase.contains("*NODE_NAME \"MCDCX_S_Crate_00\""));
        assert_eq!(ase.matches("*GEOMOBJECT").count(), 2);
        assert!(files.contains_key(&PathBuf::from("S_CratePkg/Textures/EgyptFemaleAHeadA.tga")));
    }

    #[test]
    fn stock_skins_are_referenced_not_imported() {
        let mut c = closure();
        // The Egypt head now comes with pixels but is also a stock skin.
        let stock = StockContent {
            player_skins: HashSet::from(["EgyptFemaleAHeadA".to_string()]),
            portrait: None,
            species: None,
        };
        c.materials[2].as_mut().unwrap().base_color_map = Some("EgyptFemaleAHeadA".into());
        let files = character_files(&c, "NightMerc", None, &stock).unwrap();
        assert!(!files
            .keys()
            .any(|p| p.extension().is_some_and(|x| x == "tga")));
        let uc = String::from_utf8(files[&PathBuf::from("NightMerc/Classes/NightMerc.uc")].clone())
            .unwrap();
        assert!(
            uc.contains("NUM=1 TEXTURE=PlayerSkins.EgyptFemaleAHeadA"),
            "{uc}"
        );
        assert!(!uc.contains("TEXTURE IMPORT"));
        let upl = String::from_utf8(files[&PathBuf::from("System/NightMerc.upl")].clone()).unwrap();
        assert!(upl.contains("FaceSkin=PlayerSkins.EgyptFemaleAHeadA"));
        assert!(!upl.contains("Portrait="));
        assert!(upl.contains("Species=xGame.SPECIES_Human"));
    }

    #[test]
    fn reads_portrait_and_species_from_stock_player_records() {
        let root = std::env::temp_dir().join(format!("unrealizer-upl-{}", std::process::id()));
        std::fs::create_dir_all(root.join("System")).unwrap();
        // Shaped like the stock xplayersL1.upl records.
        std::fs::write(
            root.join("System/xplayersL1.upl"),
            "[Public]\r\n\
             Player=(DefaultName=\"Diva\",Mesh=HumanFemaleA.EgyptFemaleA,species=xGame.SPECIES_Egypt,Portrait=PlayerPictures.cEgyptFemaleAA,Sex=Female,Menu=\"\")\r\n\
             Player=(DefaultName=\"Sapphire\",Mesh=HumanFemaleA.MercFemaleB,species=xGame.SPECIES_Merc,Portrait=PlayerPictures.cMercFemaleBA,Sex=Female,Menu=\"SP\")\r\n",
        )
        .unwrap();
        let s = stock_content(
            &root,
            Some("HumanFemaleA.MercFemaleB"),
            Some("humanfemalea.egyptfemalea"),
        );
        assert_eq!(s.portrait.as_deref(), Some("PlayerPictures.cEgyptFemaleAA"));
        assert_eq!(s.species.as_deref(), Some("xGame.SPECIES_Merc"));
        assert!(s.player_skins.is_empty());
        let s = stock_content(&root, None, Some("HumanFemaleA.Nobody"));
        assert_eq!((s.portrait, s.species), (None, None));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn manual_rebuild_protects_previous_package() {
        let root = super::super::tests::tmp("rebuild");
        std::fs::create_dir(root.join("System")).unwrap();
        std::fs::write(root.join("System/Hero.u"), b"old").unwrap();
        let steps = build_steps(&root, "Hero").join("\n");
        assert!(steps.find("Move System/Hero.u").unwrap() < steps.find("ucc make").unwrap());
        assert!(steps.contains("Restore"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn manual_registration_checks_editor_section() {
        let root = super::super::tests::tmp("editor-section");
        std::fs::create_dir(root.join("System")).unwrap();
        std::fs::write(
            root.join("System/UT2004.ini"),
            b"[Other]\nEditPackages=Hero\n[Editor.EditorEngine]\nEditPackages=Core\n",
        )
        .unwrap();
        assert!(build_steps(&root, "Hero")[0].contains("EditPackages=Hero"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ase_steps_name_compatible_compiler() {
        let steps = static_mesh_build_steps("Props", "Crate").join("\n");
        assert!(steps.contains("3369 UCC rejects ASE"));
        assert!(steps.contains("3374") && steps.contains("ucc-bin make"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn invalid_compiled_package_rolls_back_output_and_ini() {
        use std::os::unix::fs::PermissionsExt;
        let root = super::super::tests::tmp("bad-build");
        let system = root.join("System");
        std::fs::create_dir(&system).unwrap();
        std::fs::create_dir_all(root.join("Hero/Classes")).unwrap();
        std::fs::write(
            root.join("Hero/Classes/Hero.uc"),
            "// Generated by Unrealizer.",
        )
        .unwrap();
        let original = b"[Editor.EditorEngine]\n";
        std::fs::write(system.join("UT2004.ini"), original).unwrap();
        std::fs::write(system.join("Hero.u"), b"working").unwrap();
        let ucc = system.join("UCC");
        std::fs::write(
            &ucc,
            "#!/bin/sh\ntouch invoked\nprintf HALF > Hero.u\necho 'Success - 0 error(s), 0 warning(s)'\n",
        )
        .unwrap();
        std::fs::set_permissions(ucc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let install = super::super::GameInstall {
            game: super::super::Game::Ut2004,
            root,
        };
        assert!(compile_package(&install, "Hero").is_err());
        assert!(system.join("invoked").is_file());
        assert_eq!(std::fs::read(system.join("Hero.u")).unwrap(), b"working");
        assert_eq!(std::fs::read(system.join("UT2004.ini")).unwrap(), original);
        std::fs::remove_dir_all(install.root).unwrap();
    }

    #[test]
    fn ini_step_is_skipped_once_the_package_is_listed() {
        let root = std::env::temp_dir().join(format!("unrealizer-ini-{}", std::process::id()));
        std::fs::create_dir_all(root.join("System")).unwrap();
        assert_eq!(build_steps(&root, "NightMerc").len(), 3);
        std::fs::write(
            root.join("System/UT2004.ini"),
            "[Editor.EditorEngine]\r\nEditPackages=AssaultBP\r\nEditPackages=NightMerc\r\n",
        )
        .unwrap();
        let steps = build_steps(&root, "NightMerc");
        assert_eq!(steps.len(), 2);
        assert!(steps[0].contains("ucc make"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn character_files_emits_psa_and_anim_digest_without_stock_link() {
        use crate::ir::{IrAnimSequence, IrBoneTrack};

        let mut c = closure();
        let mut anim = IrAnimSequence::new("RunF");
        anim.rate = 10.0;
        anim.num_frames = 5;
        anim.tracks.push(IrBoneTrack {
            bone: 0,
            times: vec![0.0, 0.25],
            translations: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
            rotations: vec![[0.0, 0.0, 0.0, 1.0]; 2],
            scales: Vec::new(),
        });
        c.character.animations.push(anim);

        let files = character_files(&c, "CustomChar", None, &StockContent::default()).unwrap();
        let psa = &files[&PathBuf::from("CustomChar/Models/CustomChar.psa")];
        assert!(psa.starts_with(b"ANIMHEAD"));
        let uc =
            String::from_utf8(files[&PathBuf::from("CustomChar/Classes/CustomChar.uc")].clone())
                .unwrap();
        assert!(
            uc.contains("#exec ANIM IMPORT ANIM=CustomCharAnim ANIMFILE=Models\\CustomChar.psa")
        );
        assert!(uc.contains("#exec ANIM DIGEST ANIM=CustomCharAnim USERAWINFO VERBOSE"));
        assert!(uc.contains("#exec MESH DEFAULTANIM MESH=CustomCharMesh ANIM=CustomCharAnim"));
    }

    #[test]
    fn projectile_defaults_follow_fire_mode_settings() {
        let mut weapon = MixedWeapon {
            name: "Gun".into(),
            closure: closure(),
            parts: Default::default(),
            sockets: vec![],
            fire_modes: vec![MixedFireMode {
                mode: "primary".into(),
                projectile: None,
                projectile_class: None,
                instant_hit: false,
                properties: Default::default(),
                effects: Default::default(),
            }],
        };
        for (damage, speed) in [(120.0, 1800.0), (65.0, 900.0)] {
            weapon.fire_modes[0].properties = [
                ("damage".into(), damage),
                ("speed".into(), speed),
                ("damage_radius".into(), 250.0),
                // The donor's cap, below the first speed asked for.
                ("max_speed".into(), 900.0),
            ]
            .into();
            let files = weapon_files(&weapon, "Gun").unwrap();
            let fire = String::from_utf8_lossy(&files[Path::new("Gun/Classes/GunFire.uc")]);
            assert!(fire.contains("ProjectileClass=class'Gun.GunFireProj'"));
            let proj = String::from_utf8_lossy(&files[Path::new("Gun/Classes/GunFireProj.uc")]);
            assert!(proj.contains(&format!("Damage={damage}\n")));
            assert!(proj.contains(&format!(" Speed={speed}\n")));
            assert!(proj.contains(&format!("MaxSpeed={speed}\n")));
            assert!(proj.contains("DamageRadius=250"));
        }
        // Keys the stock rocket has no field for are ignored, not an error.
        weapon.fire_modes[0].properties = [("spread".into(), 1.0)].into();
        let files = weapon_files(&weapon, "Gun").unwrap();
        assert!(!files.contains_key(Path::new("Gun/Classes/GunFireProj.uc")));
    }

    #[test]
    fn weapon_texture_names_skip_empty_slot_placeholders() {
        let texture = |pixel: [u8; 4]| {
            let mut t = IrTexture::new("material");
            t.push_mip(IrTextureMip::new(1, 1, pixel.to_vec()).unwrap())
                .unwrap();
            Some(t)
        };
        let mut c = closure();
        c.textures = vec![texture([255, 0, 0, 255]), None, texture([0, 0, 255, 255])];
        let weapon = MixedWeapon {
            name: "Gun".into(),
            closure: c,
            parts: Default::default(),
            sockets: vec![],
            fire_modes: vec![],
        };
        let files = weapon_files(&weapon, "Gun").unwrap();
        let uc = String::from_utf8_lossy(&files[Path::new("Gun/Classes/Gun.uc")]);
        assert!(uc.contains("NUM=0 TEXTURE=material\n"), "{uc}");
        assert!(!uc.contains("NUM=1 "), "{uc}");
        assert!(uc.contains("NUM=2 TEXTURE=material_2\n"), "{uc}");
    }

    #[test]
    fn weapon_files_emits_uc_psk_and_optional_psa() {
        use std::collections::BTreeMap;

        use crate::ir::{IrAnimSequence, IrBoneTrack};
        use crate::mixer::weapon::{MixedFireMode, MixedWeapon, WeaponPart, WeaponSocket};

        let mut c = closure();
        let mut anim = IrAnimSequence::new("Fire");
        anim.rate = 30.0;
        anim.num_frames = 6;
        anim.tracks.push(IrBoneTrack {
            bone: 0,
            times: vec![0.0],
            translations: vec![[0.0, 0.0, 0.0]],
            rotations: vec![[0.0, 0.0, 0.0, 1.0]],
            scales: Vec::new(),
        });
        c.character.animations.push(anim);
        let weapon = MixedWeapon {
            name: "RocketCAR".into(),
            closure: c,
            parts: BTreeMap::from([(WeaponPart::Body, "car".into())]),
            sockets: vec![WeaponSocket {
                name: "Muzzle".into(),
                part: WeaponPart::Barrel,
                bone: "Bip01".into(),
                position: [10.0, 0.0, 0.0],
                forward: [1.0, 0.0, 0.0],
                up: [0.0, 0.0, 1.0],
            }],
            fire_modes: vec![MixedFireMode {
                mode: "primary".into(),
                projectile: Some("rocket".into()),
                projectile_class: Some("UPak.UPakRocket".into()),
                instant_hit: false,
                properties: BTreeMap::from([("fire_rate".into(), 0.4), ("damage".into(), 90.0)]),
                effects: BTreeMap::new(),
            }],
        };

        let files = weapon_files(&weapon, "RocketCAR").unwrap();
        assert!(files.contains_key(&PathBuf::from("RocketCAR/Models/RocketCAR.psk")));
        assert!(files.contains_key(&PathBuf::from("RocketCAR/Models/RocketCAR.psa")));
        assert!(files.contains_key(&PathBuf::from("RocketCAR/Classes/RocketCARFire.uc")));
        assert!(files.contains_key(&PathBuf::from("RocketCAR/Classes/RocketCARPickup.uc")));
        let uc = String::from_utf8(files[&PathBuf::from("RocketCAR/Classes/RocketCAR.uc")].clone())
            .unwrap();
        assert!(uc.contains("class RocketCAR extends Weapon;"));
        assert!(uc
            .contains("#exec MESH MODELIMPORT MESH=RocketCARMesh MODELFILE=Models\\RocketCAR.psk"));
        assert!(uc.contains("#exec ANIM DIGEST ANIM=RocketCARAnim USERAWINFO VERBOSE"));
    }

    #[test]
    fn patches_zeroed_skeletal_mesh_texture_indices_to_sequential_slots() {
        let Some(ukx) =
            crate::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), "HumanFemaleA.ukx")
        else {
            return;
        };
        let mut bytes = std::fs::read(&ukx).unwrap();
        let pkg = Package::parse(&bytes).unwrap();
        let mut target = None;
        for export in &pkg.exports {
            if !crate::assets::common::export_class_name(&pkg, export)
                .eq_ignore_ascii_case("SkeletalMesh")
            {
                continue;
            }
            if let Ok((tex_count, mats)) =
                crate::assets::ue2::skeletal_mesh_material_offsets(&pkg, export, &bytes)
            {
                if mats.len() >= 2 && tex_count >= mats.len() {
                    target = Some(mats);
                    break;
                }
            }
        }
        let mats = target.expect("expected multi-material SkeletalMesh in HumanFemaleA.ukx");
        // Zero all TextureIndex i32 entries to simulate `ucc make` bug.
        for &(offset, _, _) in &mats {
            bytes[offset..offset + 4].copy_from_slice(&0i32.to_le_bytes());
        }
        let patched = patch_compiled_skeletal_mesh_material_indices(&mut bytes).unwrap();
        assert!(patched >= 1);
        let patched_again = patch_compiled_skeletal_mesh_material_indices(&mut bytes).unwrap();
        assert_eq!(patched_again, 0, "idempotent once slots are sequential");
        for (slot, &(offset, _, _)) in mats.iter().enumerate() {
            let idx = i32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
            assert_eq!(idx, slot as i32);
        }
    }

    #[test]
    fn character_staging_refuses_stock_ragdoll_names() {
        for name in ["Alien", "BOT", "hUmAn", "Skaarj", "Jugg", "intro"] {
            let err =
                character_files(&closure(), name, None, &StockContent::default()).unwrap_err();
            assert!(
                err.to_string().contains("stock game package"),
                "{name}: {err}"
            );
        }
    }

    #[test]
    fn compile_package_refuses_reserved_stock_package_names() {
        let root =
            std::env::temp_dir().join(format!("unrealizer-stock-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("System")).unwrap();
        std::fs::write(root.join("System/UT2004.exe"), b"").unwrap();
        std::fs::write(root.join("System/UT2004.ini"), b"[Editor.EditorEngine]\r\n").unwrap();
        std::fs::write(root.join("System/UCC.exe"), b"").unwrap();
        std::fs::write(root.join("System/XWeapons.u"), b"stock").unwrap();
        let install = super::super::GameInstall {
            game: super::super::Game::Ut2004,
            root: root.clone(),
        };
        let err = compile_package(&install, "XWeapons").unwrap_err();
        assert!(err.to_string().contains("stock game package"), "{err}");
        assert_eq!(
            std::fs::read(root.join("System/XWeapons.u")).unwrap(),
            b"stock"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn weapon_files_emits_alt_fire_and_attachment_class() {
        use std::collections::BTreeMap;

        use crate::mixer::weapon::{MixedFireMode, MixedWeapon, WeaponPart};

        let weapon = MixedWeapon {
            name: "TwinFire\nEvil\"".into(),
            closure: closure(),
            parts: BTreeMap::from([(WeaponPart::Body, "car".into())]),
            sockets: vec![],
            fire_modes: vec![
                MixedFireMode {
                    mode: "primary".into(),
                    projectile: None,
                    projectile_class: None,
                    instant_hit: true,
                    properties: BTreeMap::from([
                        ("fire_rate".into(), 0.2),
                        ("damage".into(), 45.0),
                    ]),
                    effects: BTreeMap::new(),
                },
                MixedFireMode {
                    mode: "alt".into(),
                    projectile: Some("rocket".into()),
                    projectile_class: Some("UPak.UPakRocket".into()),
                    instant_hit: false,
                    properties: BTreeMap::from([("fire_rate".into(), 0.9)]),
                    effects: BTreeMap::new(),
                },
            ],
        };
        let files = weapon_files(&weapon, "TwinFire").unwrap();
        assert!(files.contains_key(&PathBuf::from("TwinFire/Classes/TwinFireAltFire.uc")));
        let uc = String::from_utf8(files[&PathBuf::from("TwinFire/Classes/TwinFire.uc")].clone())
            .unwrap();
        assert!(uc.contains("ItemName=\"TwinFireEvil\""));
        assert!(uc.contains("AttachmentClass=class'XWeapons.ShockAttachment'"));
        assert!(uc.contains("FireModeClass(0)=class'TwinFire.TwinFireFire'"));
        assert!(uc.contains("FireModeClass(1)=class'TwinFire.TwinFireAltFire'"));
    }

    #[test]
    fn character_files_emits_dxt5_alpha1_for_alpha_texture() {
        let mut c = closure();
        let tex = c
            .textures
            .get_mut(2)
            .and_then(Option::as_mut)
            .expect("slot 2 texture present");
        tex.alpha_texture = true;
        let mut body_tex = IrTexture::new("MercFemaleBBodyA");
        body_tex
            .push_mip(IrTextureMip::new(2, 2, vec![255; 16]).unwrap())
            .unwrap();
        c.textures[0] = Some(body_tex);

        let files = character_files(&c, "AlphaTest", None, &StockContent::default()).unwrap();
        let uc = String::from_utf8(files[&PathBuf::from("AlphaTest/Classes/AlphaTest.uc")].clone())
            .unwrap();
        assert!(
            uc.contains(
                "#exec TEXTURE IMPORT NAME=EgyptFemaleAHeadA FILE=Textures\\EgyptFemaleAHeadA.tga GROUP=Skins MIPS=ON DXT=5 ALPHA=1"
            ),
            "{uc}"
        );
        assert!(
            uc.contains(
                "#exec TEXTURE IMPORT NAME=MercFemaleBBodyA FILE=Textures\\MercFemaleBBodyA.tga GROUP=Skins MIPS=ON DXT=1 ALPHA=0"
            ),
            "{uc}"
        );
    }

    #[test]
    fn weapon_files_skips_dxt_for_non_pot_alpha_texture() {
        use std::collections::BTreeMap;

        use crate::mixer::weapon::{MixedWeapon, WeaponPart};

        let mut c = closure();
        let mut non_pot = IrTexture::new("NonPotGlow");
        non_pot
            .push_mip(IrTextureMip::new(3, 2, vec![128; 24]).unwrap())
            .unwrap();
        non_pot.alpha_texture = true;
        c.textures[2] = Some(non_pot);
        let weapon = MixedWeapon {
            name: "GlowGun".into(),
            closure: c,
            parts: BTreeMap::from([(WeaponPart::Body, "car".into())]),
            sockets: vec![],
            fire_modes: vec![],
        };
        let files = weapon_files(&weapon, "GlowGun").unwrap();
        let uc =
            String::from_utf8(files[&PathBuf::from("GlowGun/Classes/GlowGun.uc")].clone()).unwrap();
        assert!(
            uc.contains(
                "#exec TEXTURE IMPORT NAME=NonPotGlow FILE=Textures\\NonPotGlow.tga GROUP=Skins MIPS=OFF ALPHA=1"
            ),
            "{uc}"
        );
        assert!(!uc.contains("DXT=5 ALPHA=1"), "{uc}");
    }

    #[test]
    fn weapon_files_emits_masked_flags_for_masked_textures() {
        use std::collections::BTreeMap;

        use crate::mixer::weapon::{MixedWeapon, WeaponPart};

        let mut c = closure();
        let mut pot_masked = IrTexture::new("PotMasked");
        pot_masked
            .push_mip(IrTextureMip::new(4, 4, vec![255; 64]).unwrap())
            .unwrap();
        pot_masked.masked = true;
        let mut non_pot_masked = IrTexture::new("NonPotMasked");
        non_pot_masked
            .push_mip(IrTextureMip::new(3, 2, vec![255; 24]).unwrap())
            .unwrap();
        non_pot_masked.masked = true;
        c.textures[1] = Some(pot_masked);
        c.textures[2] = Some(non_pot_masked);

        let weapon = MixedWeapon {
            name: "MaskGun".into(),
            closure: c,
            parts: BTreeMap::from([(WeaponPart::Body, "car".into())]),
            sockets: vec![],
            fire_modes: vec![],
        };
        let files = weapon_files(&weapon, "MaskGun").unwrap();
        let uc =
            String::from_utf8(files[&PathBuf::from("MaskGun/Classes/MaskGun.uc")].clone()).unwrap();
        assert!(
            uc.contains(
                "#exec TEXTURE IMPORT NAME=PotMasked FILE=Textures\\PotMasked.tga GROUP=Skins MIPS=ON DXT=5 FLAGS=2"
            ),
            "{uc}"
        );
        assert!(
            uc.contains(
                "#exec TEXTURE IMPORT NAME=NonPotMasked FILE=Textures\\NonPotMasked.tga GROUP=Skins MIPS=OFF FLAGS=2"
            ),
            "{uc}"
        );
    }

    #[test]
    fn character_files_with_team_sorts_three_slots_by_triangles_and_emits_all_team_tgas() {
        let mut c = closure();
        // Give all 3 slots imported textures and distinct triangle counts:
        // slot 0 = 3 indices (Legs), slot 1 = 6 indices (Arms), slot 2 = 12 indices (Chest).
        let mk_tex = |name: &str| {
            let mut t = IrTexture::new(name);
            t.push_mip(IrTextureMip::new(2, 2, vec![200; 16]).unwrap())
                .unwrap();
            t
        };
        c.character.mesh.sections = vec![
            IrMeshSection {
                material_index: 0,
                first_index: 0,
                index_count: 3,
            },
            IrMeshSection {
                material_index: 1,
                first_index: 3,
                index_count: 6,
            },
            IrMeshSection {
                material_index: 2,
                first_index: 9,
                index_count: 12,
            },
        ];
        c.character.mesh.indices = vec![0; 21];
        c.textures = vec![
            Some(mk_tex("SkaarjLegs")),
            Some(mk_tex("SkaarjArms")),
            Some(mk_tex("SkaarjChest")),
        ];
        let teams: Vec<SlotTeamSkins> = (0..3)
            .map(|slot| SlotTeamSkins {
                slot,
                teams: [mk_tex("t0"), mk_tex("t1"), mk_tex("t2"), mk_tex("t3")],
                neutral: None,
            })
            .collect();
        let files =
            character_files_with_team(&c, "MultiTeam", None, &StockContent::default(), &teams)
                .unwrap();
        let uc = String::from_utf8(files[&PathBuf::from("MultiTeam/Classes/MultiTeam.uc")].clone())
            .unwrap();
        // Chest (12 tris) -> NUM=0, Arms (6 tris) -> NUM=1, Legs (3 tris) -> NUM=2.
        assert!(
            uc.contains("MESHMAP SETTEXTURE MESHMAP=MultiTeamMesh NUM=0 TEXTURE=SkaarjChest"),
            "{uc}"
        );
        assert!(
            uc.contains("MESHMAP SETTEXTURE MESHMAP=MultiTeamMesh NUM=1 TEXTURE=SkaarjArms"),
            "{uc}"
        );
        assert!(
            uc.contains("MESHMAP SETTEXTURE MESHMAP=MultiTeamMesh NUM=2 TEXTURE=SkaarjLegs"),
            "{uc}"
        );
        // All 3 slots emit _0.._3 TGAs and import lines.
        for base in ["SkaarjChest", "SkaarjArms", "SkaarjLegs"] {
            for k in 0..4 {
                let p = PathBuf::from(format!("MultiTeam/Textures/{base}_{k}.tga"));
                assert!(files.contains_key(&p), "missing {}", p.display());
                assert!(
                    uc.contains(&format!("TEXTURE IMPORT NAME={base}_{k} ")),
                    "missing import for {base}_{k} in\n{uc}"
                );
            }
        }
    }
}
